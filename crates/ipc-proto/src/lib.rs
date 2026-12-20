#[cfg(windows)]
pub mod windows_pipe;

#[cfg(windows)]
pub use windows_pipe::{OverlappedPipeHalf, OwnedOverlappedPipe};

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use thiserror::Error;

pub const PIPE_NAME: &str = r"\\.\pipe\GameSaverNext.Telemetry.v1";
pub const IPC_PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 1024 * 1024; // 1 MiB 单帧安全上限
const FLAG_ZSTD_COMPRESSED: u16 = 0x0001;
const COMPRESS_THRESHOLD_BYTES: usize = 4096;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC 帧长度非法或超过 1 MiB 上限：{0} 字节")]
    FrameTooLarge(usize),

    #[error("不兼容的 IPC 协议版本：收到 v{got}，期望 v{expected}")]
    UnsupportedProtocolVersion { got: u16, expected: u16 },

    #[error("IPC 编解码失败：{0}")]
    Codec(String),

    #[error("IPC 连接已关闭")]
    Disconnected,

    #[error("IPC IO 错误：{0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionCaptureMode {
    GuardAndAdapt,
    FullLearning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchlistEntry {
    pub game_id: String,
    /// 规范化小写 DOS 路径，支持主 exe 及同目录备选 exe
    pub executable_paths: Vec<String>,
    /// 规范化小写安装目录前缀（用于 180s Launcher Handoff）
    pub install_root: String,
    pub default_mode: SessionCaptureMode,
    pub protected_file_prefixes: Vec<String>,
    pub protected_registry_prefixes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentToDaemon {
    Hello {
        client_version: String,
        protocol_version: u16,
    },
    UpdateWatchlist {
        revision: u64,
        entries: Vec<WatchlistEntry>,
    },
    AttachGameSession {
        game_id: String,
        root_pid: u32,
        mode: SessionCaptureMode,
    },
    FlushAndStopLearning {
        session_id: String,
    },
    Heartbeat {
        seq: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveProviders {
    pub process: bool,
    pub file: bool,
    pub registry: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessNodeInfo {
    pub pid: u32,
    pub ppid: u32,
    pub image_path: String,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileSemanticOp {
    CreateAndWrite,
    ModifyInPlace,
    AtomicReplace,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedFileEvent {
    pub ts_ms: i64,
    pub pid: u32,
    pub dos_path: String,
    pub op: FileSemanticOp,
    pub write_bytes: u64,
    pub was_read_before_write: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegistrySemanticOp {
    SetValue,
    DeleteValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedRegistryEvent {
    pub ts_ms: i64,
    pub pid: u32,
    /// 已在 Daemon 侧归一化为 `<hkcu>\Software\...`
    pub template_key_path: String,
    pub value_name: String,
    pub value_type: u32,
    pub data_len: u32,
    pub op: RegistrySemanticOp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GapReason {
    RingBufferOverflow,
    EtwEventLost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DaemonToAgent {
    Welcome {
        daemon_version: String,
        etw_providers_active: ActiveProviders,
        verified_user_sid: String,
    },
    GameSessionStarted {
        session_id: String,
        game_id: String,
        root_pid: u32,
        image_path: String,
        started_at_ms: i64,
        mode: SessionCaptureMode,
    },
    ProcessTreeUpdated {
        session_id: String,
        added_pids: Vec<ProcessNodeInfo>,
    },
    FileActivityBatch {
        session_id: String,
        events: Vec<NormalizedFileEvent>,
    },
    RegistryActivityBatch {
        session_id: String,
        events: Vec<NormalizedRegistryEvent>,
    },
    GameSessionExited {
        session_id: String,
        game_id: String,
        ended_at_ms: i64,
        total_file_events: u64,
        total_registry_events: u64,
        had_telemetry_gap: bool,
    },
    TelemetryGap {
        session_id: Option<String>,
        dropped_events: u64,
        reason: GapReason,
    },
    HeartbeatAck {
        seq: u64,
        rss_bytes: u64,
        active_sessions: u32,
    },
}

/// 写入单帧：[u32 LE len][u16 LE version][u16 LE flags][payload]
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), IpcError> {
    let raw = postcard::to_stdvec(msg).map_err(|e| IpcError::Codec(e.to_string()))?;
    let (flags, payload) = if raw.len() >= COMPRESS_THRESHOLD_BYTES {
        let compressed = zstd::encode_all(raw.as_slice(), 1)
            .map_err(|e| IpcError::Codec(format!("zstd compress: {e}")))?;
        if compressed.len() < raw.len() {
            (FLAG_ZSTD_COMPRESSED, compressed)
        } else {
            (0u16, raw)
        }
    } else {
        (0u16, raw)
    };

    if payload.len() > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(payload.len()));
    }

    let mut header = [0u8; 8];
    header[0..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[4..6].copy_from_slice(&IPC_PROTOCOL_VERSION.to_le_bytes());
    header[6..8].copy_from_slice(&flags.to_le_bytes());

    writer.write_all(&header)?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

/// 读取并解码单帧，严格校验协议版本与 1 MiB 长度边界
pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> Result<T, IpcError> {
    let mut header = [0u8; 8];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
            ) =>
        {
            return Err(IpcError::Disconnected);
        }
        Err(e) => return Err(IpcError::Io(e)),
    }

    let len = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let ver = u16::from_le_bytes(header[4..6].try_into().unwrap());
    let flags = u16::from_le_bytes(header[6..8].try_into().unwrap());

    if ver != IPC_PROTOCOL_VERSION {
        return Err(IpcError::UnsupportedProtocolVersion {
            got: ver,
            expected: IPC_PROTOCOL_VERSION,
        });
    }
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(len));
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            IpcError::Disconnected
        } else {
            IpcError::Io(e)
        }
    })?;

    let decoded_bytes = if (flags & FLAG_ZSTD_COMPRESSED) != 0 {
        let mut decoder = zstd::stream::Decoder::new(payload.as_slice())
            .map_err(|e| IpcError::Codec(format!("zstd decoder init: {e}")))?;
        let mut out = Vec::new();
        // 解压也受 4 MiB 安全上界保护，防解压炸弹
        let mut limited = decoder.by_ref().take((MAX_FRAME_BYTES * 4) as u64 + 1);
        limited.read_to_end(&mut out)?;
        if out.len() > MAX_FRAME_BYTES * 4 {
            return Err(IpcError::FrameTooLarge(out.len()));
        }
        out
    } else {
        payload
    };

    postcard::from_bytes(&decoded_bytes).map_err(|e| IpcError::Codec(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_roundtrip_handles_small_and_large_compressed_messages_and_rejects_oversize() {
        // 1. 小消息不压缩往返
        let msg = AgentToDaemon::Hello {
            client_version: "2.0.0".into(),
            protocol_version: IPC_PROTOCOL_VERSION,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).unwrap();
        assert_eq!(u16::from_le_bytes([buf[6], buf[7]]), 0);
        let decoded: AgentToDaemon = read_frame(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(decoded, msg);

        // 2. 大消息触发 Zstd 压缩往返
        let big_events: Vec<NormalizedFileEvent> = (0..120)
            .map(|i| NormalizedFileEvent {
                ts_ms: 1_700_000_000_000 + i,
                pid: 4242,
                dos_path: format!(r"C:\Users\Player\AppData\Roaming\MyGame\Saves\slot_{i:03}.sav"),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 65536,
                was_read_before_write: true,
            })
            .collect();
        let batch = DaemonToAgent::FileActivityBatch {
            session_id: "sess-1".into(),
            events: big_events,
        };
        let mut zbuf = Vec::new();
        write_frame(&mut zbuf, &batch).unwrap();
        assert_eq!(
            u16::from_le_bytes([zbuf[6], zbuf[7]]) & FLAG_ZSTD_COMPRESSED,
            FLAG_ZSTD_COMPRESSED
        );
        let decoded_batch: DaemonToAgent = read_frame(&mut Cursor::new(&zbuf)).unwrap();
        assert_eq!(decoded_batch, batch);

        // 3. 超 1 MiB 长度头立即拒绝
        let mut bad_header = [0u8; 8];
        bad_header[0..4].copy_from_slice(&((MAX_FRAME_BYTES as u32) + 1).to_le_bytes());
        bad_header[4..6].copy_from_slice(&IPC_PROTOCOL_VERSION.to_le_bytes());
        let err = read_frame::<_, AgentToDaemon>(&mut Cursor::new(&bad_header));
        assert!(matches!(err, Err(IpcError::FrameTooLarge(_))));
    }
}
