use crate::error::SyncError;
use argon2::{Algorithm, Argon2, Params, Version};
use bytes::Bytes;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const GSEC_MAGIC: &[u8; 4] = b"GSEC";
pub const GSEC_FORMAT_VERSION: u16 = 1;
pub const GSEC_CIPHER_CHACHA20_POLY1305: u16 = 1;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const REPO_FORMAT_VERSION: u32 = 1;

const KEY_WRAP_AAD_PASSPHRASE: &[u8] = b"gamesaver-v2\0keywrap-passphrase\0v1";
const KEY_WRAP_AAD_RECOVERY: &[u8] = b"gamesaver-v2\0keywrap-recovery\0v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KdfParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt_hex: String,
}

impl KdfParams {
    /// 生产默认 Argon2id 参数（64 MiB / 3 轮 / 4 并发）
    pub fn production_default() -> Self {
        let mut salt = [0u8; 16];
        OsRng.fill_bytes(&mut salt);
        Self {
            m_cost_kib: 65_536,
            t_cost: 3,
            p_cost: 4,
            salt_hex: hex_encode(&salt),
        }
    }

    /// 轻量测试参数（便于 CI 毫秒级测试，不影响安全协议结构）
    pub fn fast_for_test() -> Self {
        let mut salt = [0u8; 16];
        OsRng.fill_bytes(&mut salt);
        Self {
            m_cost_kib: 1024,
            t_cost: 1,
            p_cost: 1,
            salt_hex: hex_encode(&salt),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyEnvelope {
    pub kdf: KdfParams,
    /// 用口令派生 KEK 加密包装的 32 字节 MasterKey（含 12B Nonce + 密文 + 16B Tag）
    pub wrapped_by_passphrase_hex: String,
    /// 用 32 字节恢复密钥加密包装的同一 MasterKey（支持离线找回）
    pub wrapped_by_recovery_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoMetadata {
    pub format_version: u32,
    pub repo_id: String,
    pub e2e_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_envelope: Option<KeyEnvelope>,
}

/// 256-bit 仓库主密钥
#[derive(Clone)]
pub struct MasterKey([u8; KEY_LEN]);

impl MasterKey {
    pub fn generate() -> Self {
        let mut raw = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut raw);
        Self(raw)
    }

    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl Drop for MasterKey {
    fn drop(&mut self) {
        // 清理栈上密钥字节
        for b in &mut self.0 {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

/// 32 字节离线恢复密钥（格式化为分组十六进制/易于抄录备份的格式）
#[derive(Clone)]
pub struct RecoveryKey([u8; KEY_LEN]);

impl RecoveryKey {
    pub fn generate() -> Self {
        let mut raw = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut raw);
        Self(raw)
    }

    pub fn to_grouped_string(&self) -> String {
        let hex = hex_encode(&self.0).to_ascii_uppercase();
        hex.as_bytes()
            .chunks(8)
            .map(|c| std::str::from_utf8(c).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("-")
    }

    pub fn parse_grouped(input: &str) -> Result<Self, SyncError> {
        let clean: String = input
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        let raw = hex_decode(&clean).map_err(|_| SyncError::BadPassphrase)?;
        if raw.len() != KEY_LEN {
            return Err(SyncError::BadPassphrase);
        }
        let mut arr = [0u8; KEY_LEN];
        arr.copy_from_slice(&raw);
        Ok(Self(arr))
    }
}

impl RepoMetadata {
    pub fn new_plain() -> Self {
        Self {
            format_version: REPO_FORMAT_VERSION,
            repo_id: Uuid::new_v4().to_string(),
            e2e_enabled: false,
            key_envelope: None,
        }
    }

    pub fn new_encrypted(
        passphrase: &str,
        kdf: KdfParams,
    ) -> Result<(Self, MasterKey, RecoveryKey), SyncError> {
        let master = MasterKey::generate();
        let recovery = RecoveryKey::generate();
        let kek = derive_kek(passphrase, &kdf)?;

        let wrapped_pass = wrap_key_bytes(&kek, master.as_bytes(), KEY_WRAP_AAD_PASSPHRASE)?;
        let wrapped_rec = wrap_key_bytes(&recovery.0, master.as_bytes(), KEY_WRAP_AAD_RECOVERY)?;

        let meta = Self {
            format_version: REPO_FORMAT_VERSION,
            repo_id: Uuid::new_v4().to_string(),
            e2e_enabled: true,
            key_envelope: Some(KeyEnvelope {
                kdf,
                wrapped_by_passphrase_hex: hex_encode(&wrapped_pass),
                wrapped_by_recovery_hex: hex_encode(&wrapped_rec),
            }),
        };
        Ok((meta, master, recovery))
    }

    pub fn unlock_with_passphrase(&self, passphrase: &str) -> Result<MasterKey, SyncError> {
        let env = self
            .key_envelope
            .as_ref()
            .ok_or(SyncError::CryptoIntegrity("仓库未包含加密信封".into()))?;
        let kek = derive_kek(passphrase, &env.kdf)?;
        let wrapped =
            hex_decode(&env.wrapped_by_passphrase_hex).map_err(SyncError::CryptoIntegrity)?;
        let raw = unwrap_key_bytes(&kek, &wrapped, KEY_WRAP_AAD_PASSPHRASE)?;
        Ok(MasterKey(raw))
    }

    pub fn unlock_with_recovery_key(&self, recovery: &RecoveryKey) -> Result<MasterKey, SyncError> {
        let env = self
            .key_envelope
            .as_ref()
            .ok_or(SyncError::CryptoIntegrity("仓库未包含加密信封".into()))?;
        let wrapped =
            hex_decode(&env.wrapped_by_recovery_hex).map_err(SyncError::CryptoIntegrity)?;
        let raw = unwrap_key_bytes(&recovery.0, &wrapped, KEY_WRAP_AAD_RECOVERY)?;
        Ok(MasterKey(raw))
    }
}

pub trait PayloadCodec: Send + Sync {
    fn is_encrypted(&self) -> bool;
    fn encode(&self, remote_path: &str, plaintext: &[u8]) -> Result<Bytes, SyncError>;
    fn decode(&self, remote_path: &str, wire: &[u8]) -> Result<Bytes, SyncError>;
}

/// 明文直通编码器（关闭 E2E 加密时使用）
#[derive(Debug, Default, Clone)]
pub struct PlainCodec;

impl PayloadCodec for PlainCodec {
    fn is_encrypted(&self) -> bool {
        false
    }

    fn encode(&self, _remote_path: &str, plaintext: &[u8]) -> Result<Bytes, SyncError> {
        Ok(Bytes::copy_from_slice(plaintext))
    }

    fn decode(&self, _remote_path: &str, wire: &[u8]) -> Result<Bytes, SyncError> {
        Ok(Bytes::copy_from_slice(wire))
    }
}

/// `GSEC` 客户端端到端加密编码器（ChaCha20-Poly1305 AEAD + 强制路径 AAD 绑定）
pub struct AeadCodec {
    master_key: MasterKey,
}

impl AeadCodec {
    pub fn new(master_key: MasterKey) -> Self {
        Self { master_key }
    }
}

impl PayloadCodec for AeadCodec {
    fn is_encrypted(&self) -> bool {
        true
    }

    fn encode(&self, remote_path: &str, plaintext: &[u8]) -> Result<Bytes, SyncError> {
        let cipher = ChaCha20Poly1305::new(self.master_key.as_bytes().into());
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let aad = build_aad(remote_path, GSEC_FORMAT_VERSION);

        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| SyncError::CryptoIntegrity("AEAD 加密失败".into()))?;

        let mut out = Vec::with_capacity(4 + 2 + 2 + NONCE_LEN + ciphertext.len());
        out.extend_from_slice(GSEC_MAGIC);
        out.extend_from_slice(&GSEC_FORMAT_VERSION.to_le_bytes());
        out.extend_from_slice(&GSEC_CIPHER_CHACHA20_POLY1305.to_le_bytes());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(Bytes::from(out))
    }

    fn decode(&self, remote_path: &str, wire: &[u8]) -> Result<Bytes, SyncError> {
        const HEADER_LEN: usize = 4 + 2 + 2 + NONCE_LEN;
        if wire.len() < HEADER_LEN + 16 {
            return Err(SyncError::CryptoIntegrity("GSEC 密文长度不足".into()));
        }
        if &wire[0..4] != GSEC_MAGIC {
            return Err(SyncError::CryptoIntegrity("无效的 GSEC 魔数头".into()));
        }
        let ver = u16::from_le_bytes([wire[4], wire[5]]);
        let cipher_id = u16::from_le_bytes([wire[6], wire[7]]);
        if ver != GSEC_FORMAT_VERSION || cipher_id != GSEC_CIPHER_CHACHA20_POLY1305 {
            return Err(SyncError::CryptoIntegrity(format!(
                "不支持的 GSEC 版本/算法：v{ver}/cipher={cipher_id}"
            )));
        }

        let nonce = Nonce::from_slice(&wire[8..8 + NONCE_LEN]);
        let ciphertext = &wire[HEADER_LEN..];
        let aad = build_aad(remote_path, ver);

        let cipher = ChaCha20Poly1305::new(self.master_key.as_bytes().into());
        let plaintext = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| {
                SyncError::CryptoIntegrity(format!(
                    "密文认证失败（密钥不匹配、数据篡改或路径替换：{remote_path}）"
                ))
            })?;
        Ok(Bytes::from(plaintext))
    }
}

fn build_aad(remote_path: &str, version: u16) -> Vec<u8> {
    let norm = remote_path.trim_start_matches('/');
    let mut aad = Vec::with_capacity(14 + norm.len() + 3);
    aad.extend_from_slice(b"gamesaver-v2\0");
    aad.extend_from_slice(norm.as_bytes());
    aad.push(0);
    aad.extend_from_slice(&version.to_be_bytes());
    aad
}

fn derive_kek(passphrase: &str, kdf: &KdfParams) -> Result<[u8; KEY_LEN], SyncError> {
    let salt = hex_decode(&kdf.salt_hex).map_err(SyncError::CryptoIntegrity)?;
    let params = Params::new(kdf.m_cost_kib, kdf.t_cost, kdf.p_cost, Some(KEY_LEN))
        .map_err(|e| SyncError::CryptoIntegrity(format!("Argon2 参数无效：{e}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; KEY_LEN];
    argon2
        .hash_password_into(passphrase.as_bytes(), &salt, &mut out)
        .map_err(|e| SyncError::CryptoIntegrity(format!("Argon2 派生失败：{e}")))?;
    Ok(out)
}

fn wrap_key_bytes(kek: &[u8; KEY_LEN], secret: &[u8; KEY_LEN], aad: &[u8]) -> Result<Vec<u8>, SyncError> {
    let cipher = ChaCha20Poly1305::new(kek.into());
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: secret, aad })
        .map_err(|_| SyncError::CryptoIntegrity("密钥包装失败".into()))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

fn unwrap_key_bytes(kek: &[u8; KEY_LEN], wrapped: &[u8], aad: &[u8]) -> Result<[u8; KEY_LEN], SyncError> {
    if wrapped.len() != NONCE_LEN + KEY_LEN + 16 {
        return Err(SyncError::CryptoIntegrity("密钥信封长度异常".into()));
    }
    let cipher = ChaCha20Poly1305::new(kek.into());
    let pt = cipher
        .decrypt(
            Nonce::from_slice(&wrapped[..NONCE_LEN]),
            Payload {
                msg: &wrapped[NONCE_LEN..],
                aad,
            },
        )
        .map_err(|_| SyncError::BadPassphrase)?;
    let mut key = [0u8; KEY_LEN];
    key.copy_from_slice(&pt);
    Ok(key)
}

/// Windows DPAPI 本机凭据密封（仅当前登录 Windows 用户可解密，用于本地缓存 MasterKey 与云连接配置）
#[cfg(windows)]
pub fn dpapi_seal(plaintext: &[u8]) -> Result<Vec<u8>, SyncError> {
    use std::ptr;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(SyncError::CryptoIntegrity(format!(
            "DPAPI CryptProtectData 失败：{}",
            std::io::Error::last_os_error()
        )));
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let sealed = slice.to_vec();
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(sealed)
}

#[cfg(windows)]
pub fn dpapi_unseal(sealed: &[u8]) -> Result<Vec<u8>, SyncError> {
    use std::ptr;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: sealed.len() as u32,
        pbData: sealed.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(SyncError::CryptoIntegrity(format!(
            "DPAPI CryptUnprotectData 失败：{}",
            std::io::Error::last_os_error()
        )));
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let plain = slice.to_vec();
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(plain)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(TABLE[(b >> 4) as usize] as char);
        out.push(TABLE[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("十六进制长度不是偶数".to_string());
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0]).ok_or_else(|| "非法十六进制字符".to_string())?;
        let lo = hex_nibble(pair[1]).ok_or_else(|| "非法十六进制字符".to_string())?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
