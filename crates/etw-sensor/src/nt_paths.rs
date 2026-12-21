use std::collections::HashMap;

const REGISTRY_NOISE_PREFIXES: &[&str] = &[
    "software\\microsoft\\windows\\currentversion\\explorer",
    "software\\microsoft\\windows\\currentversion\\internet settings",
    "software\\microsoft\\directinput",
    "software\\microsoft\\direct3d",
    "software\\microsoft\\multimedia",
    "software\\microsoft\\windows nt",
    "software\\microsoft\\spelling",
    "software\\microsoft\\ctf",
    "software\\microsoft\\inputmethod",
    "software\\microsoft\\speech",
    "software\\microsoft\\cryptography",
    "software\\microsoft\\systemcertificates",
    "software\\microsoft\\edge",
    "software\\microsoft\\internet explorer",
    "software\\nwjs",
    "software\\chromium",
    "software\\google\\chrome",
    "software\\google\\update",
    "software\\electron",
    "software\\valve\\steam",
    "software\\nvidia corporation",
    "software\\amd",
    "software\\intel",
    "software\\khronos",
    "software\\tencent\\wetype",
    "software\\sogouinput",
    "software\\classes",
    "software\\policies",
    "control panel",
    "environment",
    "keyboard layout",
    "volatile environment",
];

#[derive(Debug, Clone, Default)]
pub struct NtPathMapper {
    /// Lowercase `\device\harddiskvolume3` -> `C:`
    device_to_drive: HashMap<String, String>,
}

impl NtPathMapper {
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut device_to_drive = HashMap::new();
        for (dev, drive) in pairs {
            let norm_dev = dev
                .into()
                .trim_end_matches('\\')
                .to_ascii_lowercase();
            let norm_drive = drive.into().trim_end_matches('\\').to_string();
            if !norm_dev.is_empty() && !norm_drive.is_empty() {
                device_to_drive.insert(norm_dev, norm_drive);
            }
        }
        Self { device_to_drive }
    }

    /// 枚举当前 Windows 宿主机的所有 DOS 盘符（A:~Z:）并缓存其底层 NT 设备名。
    pub fn detect_host() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

            let mut pairs = Vec::new();
            for letter in b'A'..=b'Z' {
                let drive = format!("{}:", letter as char);
                let wide_drive: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
                let mut buf = vec![0u16; 512];
                let len = unsafe {
                    QueryDosDeviceW(wide_drive.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
                };
                if len > 0 {
                    let end = buf
                        .iter()
                        .take(len as usize)
                        .position(|c| *c == 0)
                        .unwrap_or(len as usize);
                    let device = String::from_utf16_lossy(&buf[..end]);
                    if !device.is_empty() {
                        pairs.push((device, drive));
                    }
                }
            }
            Self::from_pairs(pairs)
        }
        #[cfg(not(windows))]
        {
            Self::default()
        }
    }

    /// 将 `\Device\HarddiskVolume3\Games\Foo.exe` 或 `\??\C:\Games\Foo.exe` 转为标准 DOS 路径 `C:\Games\Foo.exe`
    pub fn nt_to_dos(&self, raw_path: &str) -> String {
        let trimmed = raw_path.trim();
        if let Some(rest) = trimmed.strip_prefix(r"\??\") {
            return rest.to_string();
        }
        if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
        let lower = trimmed.to_ascii_lowercase();
        for (dev, drive) in &self.device_to_drive {
            if lower == *dev {
                return format!("{drive}\\");
            }
            if lower.starts_with(&format!("{dev}\\")) {
                return format!("{drive}{}", &trimmed[dev.len()..]);
            }
        }
        trimmed.to_string()
    }

    /// 将内核注册表路径 `\REGISTRY\USER\<SID>\Software\Vendor\Game` 归一化为 `<hkcu>\Software\Vendor\Game`。
    /// 严格过滤跨用户 SID 与高频 Windows 系统噪声前缀（前置丢弃，不占用 IPC 带宽）。
    pub fn normalize_user_registry_path(
        &self,
        nt_key_path: &str,
        verified_user_sid: &str,
    ) -> Option<String> {
        let unified = nt_key_path.trim().replace('/', "\\");
        let lower = unified.to_ascii_lowercase();

        let subkey = if let Some(rest) = lower.strip_prefix("\\registry\\user\\") {
            let sid_lower = verified_user_sid.to_ascii_lowercase();
            let prefix = format!("{sid_lower}\\");
            if !rest.starts_with(&prefix) {
                return None;
            }
            let offset = "\\registry\\user\\".len() + prefix.len();
            unified.get(offset..)?.trim_matches('\\')
        } else if let Some(rest) = lower.strip_prefix("hkcu\\") {
            let _ = rest;
            unified.get("hkcu\\".len()..)?.trim_matches('\\')
        } else if let Some(rest) = lower.strip_prefix("<hkcu>\\") {
            let _ = rest;
            unified.get("<hkcu>\\".len()..)?.trim_matches('\\')
        } else {
            return None;
        };

        if subkey.is_empty() {
            return None;
        }
        let sub_lower = subkey.to_ascii_lowercase();
        if REGISTRY_NOISE_PREFIXES
            .iter()
            .any(|p| sub_lower == *p || sub_lower.starts_with(&format!("{p}\\")))
        {
            return None;
        }
        Some(format!("<hkcu>\\{subkey}"))
    }
}
