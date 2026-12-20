use crate::crypto::{hex_decode, hex_encode};
use crate::error::SyncError;
use gamesaver_save_vault::CasObjectKind;
use serde::{Deserialize, Serialize};

pub const GSPK_MAGIC: &[u8; 4] = b"GSPK";
pub const GSPK_FORMAT_VERSION: u16 = 1;
const PACK_HEADER_LEN: usize = 16;
const PACK_ENTRY_HEADER_LEN: usize = 32 + 1 + 4;
const PACK_TRAILER_LEN: usize = 32;

#[derive(Debug, Clone)]
pub struct PackInputEntry {
    pub object_hash: String,
    pub kind: CasObjectKind,
    /// 已在本地 CAS 中 Zstd 压缩好的字节（零重复压缩）
    pub zstd_payload: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackIndexEntry {
    pub object_hash: String,
    pub kind: CasObjectKind,
    /// 指向 Packfile 明文中该条目的 `zstd_payload` 起始字节偏移（供 Range 读取直取）
    pub payload_offset: u64,
    pub stored_len: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackIndex {
    pub format_version: u16,
    pub pack_hash: String,
    pub entries: Vec<PackIndexEntry>,
}

#[derive(Debug, Clone)]
pub struct BuiltPack {
    pub pack_hash: String,
    pub pack_bytes: Vec<u8>,
    pub index: PackIndex,
}

#[derive(Debug, Clone)]
pub struct UnpackedObject {
    pub object_hash: String,
    pub kind: CasObjectKind,
    pub zstd_payload: Vec<u8>,
}

/// 将一组待上传 CAS 对象按 `target_pack_bytes`（默认 16 MiB）分批打包为 `GSPK` Packfile 与对应 `.idx`
pub fn build_packs(
    entries: Vec<PackInputEntry>,
    target_pack_bytes: usize,
) -> Result<Vec<BuiltPack>, SyncError> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let limit = target_pack_bytes.max(64 * 1024);
    let mut batches: Vec<Vec<PackInputEntry>> = Vec::new();
    let mut current: Vec<PackInputEntry> = Vec::new();
    let mut current_size: usize = PACK_HEADER_LEN + PACK_TRAILER_LEN;

    for entry in entries {
        let entry_size = PACK_ENTRY_HEADER_LEN + entry.zstd_payload.len();
        if !current.is_empty() && current_size + entry_size > limit {
            batches.push(std::mem::take(&mut current));
            current_size = PACK_HEADER_LEN + PACK_TRAILER_LEN;
        }
        current_size += entry_size;
        current.push(entry);
    }
    if !current.is_empty() {
        batches.push(current);
    }

    let mut built = Vec::with_capacity(batches.len());
    for batch in batches {
        built.push(encode_single_pack(batch)?);
    }
    Ok(built)
}

fn encode_single_pack(entries: Vec<PackInputEntry>) -> Result<BuiltPack, SyncError> {
    let total_est: usize = PACK_HEADER_LEN
        + PACK_TRAILER_LEN
        + entries
            .iter()
            .map(|e| PACK_ENTRY_HEADER_LEN + e.zstd_payload.len())
            .sum::<usize>();

    let mut buf = Vec::with_capacity(total_est);
    buf.extend_from_slice(GSPK_MAGIC);
    buf.extend_from_slice(&GSPK_FORMAT_VERSION.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // flags
    buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // reserved

    let mut idx_entries = Vec::with_capacity(entries.len());
    for e in entries {
        let hash_bytes = hex_decode(&e.object_hash)
            .map_err(|err| SyncError::CorruptedPack(format!("非法对象哈希：{err}")))?;
        if hash_bytes.len() != 32 {
            return Err(SyncError::CorruptedPack("对象哈希长度不为 32 字节".into()));
        }
        buf.extend_from_slice(&hash_bytes);
        buf.push(kind_to_u8(e.kind));
        buf.extend_from_slice(&(e.zstd_payload.len() as u32).to_le_bytes());
        let payload_offset = buf.len() as u64;
        buf.extend_from_slice(&e.zstd_payload);

        idx_entries.push(PackIndexEntry {
            object_hash: e.object_hash,
            kind: e.kind,
            payload_offset,
            stored_len: e.zstd_payload.len() as u32,
        });
    }

    let trailer = blake3::hash(&buf);
    buf.extend_from_slice(trailer.as_bytes());
    let pack_hash = trailer.to_hex().to_string();

    Ok(BuiltPack {
        pack_hash: pack_hash.clone(),
        pack_bytes: buf,
        index: PackIndex {
            format_version: GSPK_FORMAT_VERSION,
            pack_hash,
            entries: idx_entries,
        },
    })
}

/// 校验整包 `GSPK` 魔数头与 32B BLAKE3 Trailer，并解出包内全部对象
pub fn verify_and_unpack_all(pack_bytes: &[u8]) -> Result<Vec<UnpackedObject>, SyncError> {
    if pack_bytes.len() < PACK_HEADER_LEN + PACK_TRAILER_LEN {
        return Err(SyncError::CorruptedPack("Packfile 长度不足".into()));
    }
    if &pack_bytes[0..4] != GSPK_MAGIC {
        return Err(SyncError::CorruptedPack("无效的 GSPK 魔数头".into()));
    }
    let ver = u16::from_le_bytes([pack_bytes[4], pack_bytes[5]]);
    if ver != GSPK_FORMAT_VERSION {
        return Err(SyncError::CorruptedPack(format!(
            "不支持的 GSPK 版本：v{ver}"
        )));
    }
    let count = u32::from_le_bytes(pack_bytes[8..12].try_into().unwrap()) as usize;

    let body_end = pack_bytes.len() - PACK_TRAILER_LEN;
    let expected_trailer = &pack_bytes[body_end..];
    let actual = blake3::hash(&pack_bytes[..body_end]);
    if actual.as_bytes() != expected_trailer {
        return Err(SyncError::CorruptedPack("Packfile BLAKE3 Trailer 校验失败".into()));
    }

    let mut cursor = PACK_HEADER_LEN;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if cursor + PACK_ENTRY_HEADER_LEN > body_end {
            return Err(SyncError::CorruptedPack("Packfile 条目头截断".into()));
        }
        let hash_hex = hex_encode(&pack_bytes[cursor..cursor + 32]);
        let kind = u8_to_kind(pack_bytes[cursor + 32])?;
        let len = u32::from_le_bytes(pack_bytes[cursor + 33..cursor + 37].try_into().unwrap())
            as usize;
        cursor += PACK_ENTRY_HEADER_LEN;
        if cursor + len > body_end {
            return Err(SyncError::CorruptedPack("Packfile 条目载荷截断".into()));
        }
        let payload = pack_bytes[cursor..cursor + len].to_vec();
        cursor += len;
        out.push(UnpackedObject {
            object_hash: hash_hex,
            kind,
            zstd_payload: payload,
        });
    }

    if cursor != body_end {
        return Err(SyncError::CorruptedPack("Packfile 存在未解析尾部字节".into()));
    }
    Ok(out)
}

pub fn encode_pack_index(index: &PackIndex) -> Result<Vec<u8>, SyncError> {
    postcard::to_stdvec(index).map_err(|e| SyncError::Codec(format!("encode PackIndex: {e}")))
}

pub fn decode_pack_index(bytes: &[u8]) -> Result<PackIndex, SyncError> {
    postcard::from_bytes(bytes).map_err(|e| SyncError::Codec(format!("decode PackIndex: {e}")))
}

fn kind_to_u8(kind: CasObjectKind) -> u8 {
    match kind {
        CasObjectKind::WholeFile => 1,
        CasObjectKind::Chunk => 2,
        CasObjectKind::ChunkList => 3,
        CasObjectKind::RegistryTree => 4,
    }
}

fn u8_to_kind(code: u8) -> Result<CasObjectKind, SyncError> {
    match code {
        1 => Ok(CasObjectKind::WholeFile),
        2 => Ok(CasObjectKind::Chunk),
        3 => Ok(CasObjectKind::ChunkList),
        4 => Ok(CasObjectKind::RegistryTree),
        other => Err(SyncError::CorruptedPack(format!("未知 CAS 对象类型：{other}"))),
    }
}
