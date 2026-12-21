use crate::error::VaultError;
use gamesaver_rule_engine::RegistryScopeRule;
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryTree {
    pub root_subkey: String,
    /// 按 subkey_rel 字典序严格排序
    pub keys: Vec<RegistryKeyNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryKeyNode {
    /// "" 表示根键自身
    pub subkey_rel: String,
    /// 按 value name 字典序严格排序
    pub values: Vec<RegistryValueItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryValueItem {
    /// "" 表示注册表键默认值 (Default)
    pub name: String,
    pub value_type: RegValueKind,
    /// Windows 原生字节流，100% 无损保真
    pub raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegValueKind {
    None,
    Sz,
    ExpandSz,
    Binary,
    Dword,
    DwordBigEndian,
    MultiSz,
    Qword,
}

impl RegistryTree {
    pub fn key_count(&self) -> u32 {
        self.keys.len() as u32
    }

    pub fn value_count(&self) -> u32 {
        self.keys.iter().map(|k| k.values.len() as u32).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn canonicalize(&mut self) {
        self.keys.sort_by(|a, b| a.subkey_rel.cmp(&b.subkey_rel));
        for k in &mut self.keys {
            k.values.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }
}

pub trait RegistryBackend: Send + Sync {
    /// 读取 HKCU 子树并应用规则中的 `include_values` / `exclude_values` / `exclude_subkeys` 过滤。
    /// 若根键尚不存在，返回 `Ok(None)`。
    fn capture_subtree(
        &self,
        subkey: &str,
        rule: &RegistryScopeRule,
    ) -> Result<Option<RegistryTree>, VaultError>;

    /// 差分恢复 HKCU 子树：
    /// - 写入目标快照中存在的所有键值；
    /// - 清理目标快照中不存在、但未命中 `exclude_values` / `exclude_subkeys` 的脏键值（保留本机屏幕分辨率等排除配置）。
    fn restore_subtree(
        &self,
        subkey: &str,
        target: Option<&RegistryTree>,
        rule: &RegistryScopeRule,
    ) -> Result<(), VaultError>;
}

pub struct CompiledRegistryFilter {
    include_values: Option<GlobSet>,
    exclude_values: Option<GlobSet>,
    exclude_subkeys: Option<GlobSet>,
}

impl CompiledRegistryFilter {
    pub fn from_rule(rule: &RegistryScopeRule) -> Self {
        Self {
            include_values: build_ci_globset(&rule.include_values),
            exclude_values: build_ci_globset(&rule.exclude_values),
            exclude_subkeys: build_ci_globset(&rule.exclude_subkeys),
        }
    }

    pub fn is_subkey_excluded(&self, subkey_rel: &str) -> bool {
        if subkey_rel.is_empty() {
            return false;
        }
        self.exclude_subkeys
            .as_ref()
            .map(|gs| gs.is_match(subkey_rel.to_ascii_lowercase()))
            .unwrap_or(false)
    }

    pub fn is_value_protected(&self, value_name: &str) -> bool {
        let lower = value_name.to_ascii_lowercase();
        if let Some(ex) = &self.exclude_values {
            if ex.is_match(&lower) {
                return false;
            }
        }
        if let Some(inc) = &self.include_values {
            return inc.is_match(&lower);
        }
        true
    }
}

fn build_ci_globset(patterns: &[String]) -> Option<GlobSet> {
    if patterns.is_empty() {
        return None;
    }
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        if let Ok(g) = Glob::new(&p.to_ascii_lowercase()) {
            builder.add(g);
        }
    }
    builder.build().ok()
}

type InMemoryKeyMap = BTreeMap<String, (String, BTreeMap<String, RegistryValueItem>)>;

/// 内存注册表后端（便于非 Windows 环境与高速隔离单元测试）
#[derive(Default)]
pub struct InMemoryRegistryBackend {
    /// full_subkey_lower -> (original_subkey, BTreeMap<value_name, RegistryValueItem>)
    keys: Mutex<InMemoryKeyMap>,
}

impl InMemoryRegistryBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_value(&self, full_subkey: &str, item: RegistryValueItem) {
        let mut guard = self.keys.lock().unwrap();
        let norm = full_subkey.trim_matches('\\').to_string();
        let entry = guard
            .entry(norm.to_ascii_lowercase())
            .or_insert_with(|| (norm, BTreeMap::new()));
        entry.1.insert(item.name.clone(), item);
    }

    pub fn get_value(&self, full_subkey: &str, name: &str) -> Option<RegistryValueItem> {
        let guard = self.keys.lock().unwrap();
        let key = full_subkey.trim_matches('\\').to_ascii_lowercase();
        guard.get(&key)?.1.get(name).cloned()
    }
}

impl RegistryBackend for InMemoryRegistryBackend {
    fn capture_subtree(
        &self,
        subkey: &str,
        rule: &RegistryScopeRule,
    ) -> Result<Option<RegistryTree>, VaultError> {
        let filter = CompiledRegistryFilter::from_rule(rule);
        let root_clean = subkey.trim_matches('\\');
        let root_lower = root_clean.to_ascii_lowercase();
        let prefix = format!("{root_lower}\\");

        let guard = self.keys.lock().unwrap();
        let mut found_any = false;
        let mut nodes = Vec::new();

        for (k_lower, (orig, vals)) in guard.iter() {
            let rel = if k_lower == &root_lower {
                found_any = true;
                String::new()
            } else if k_lower.starts_with(&prefix) {
                found_any = true;
                orig[root_clean.len() + 1..].to_string()
            } else {
                continue;
            };
            if filter.is_subkey_excluded(&rel) {
                continue;
            }
            let values: Vec<RegistryValueItem> = vals
                .values()
                .filter(|v| filter.is_value_protected(&v.name))
                .cloned()
                .collect();
            nodes.push(RegistryKeyNode {
                subkey_rel: rel,
                values,
            });
        }

        if !found_any {
            return Ok(None);
        }
        let mut tree = RegistryTree {
            root_subkey: root_clean.to_string(),
            keys: nodes,
        };
        tree.canonicalize();
        Ok(Some(tree))
    }

    fn restore_subtree(
        &self,
        subkey: &str,
        target: Option<&RegistryTree>,
        rule: &RegistryScopeRule,
    ) -> Result<(), VaultError> {
        let filter = CompiledRegistryFilter::from_rule(rule);
        let root_clean = subkey.trim_matches('\\');
        let root_lower = root_clean.to_ascii_lowercase();
        let prefix = format!("{root_lower}\\");

        let mut guard = self.keys.lock().unwrap();

        // 1. 删除现有受保护但不在目标中的值（保留被 exclude_values 排除的值）
        let mut empty_keys = Vec::new();
        for (k_lower, (orig, vals)) in guard.iter_mut() {
            let rel = if k_lower == &root_lower {
                String::new()
            } else if k_lower.starts_with(&prefix) {
                orig[root_clean.len() + 1..].to_string()
            } else {
                continue;
            };
            if filter.is_subkey_excluded(&rel) {
                continue;
            }
            vals.retain(|name, _| !filter.is_value_protected(name));
            if vals.is_empty() {
                empty_keys.push(k_lower.clone());
            }
        }
        for k in empty_keys {
            guard.remove(&k);
        }

        // 2. 写入目标快照中的所有键值
        if let Some(tree) = target {
            for node in &tree.keys {
                if filter.is_subkey_excluded(&node.subkey_rel) {
                    continue;
                }
                let full = if node.subkey_rel.is_empty() {
                    root_clean.to_string()
                } else {
                    format!("{root_clean}\\{}", node.subkey_rel)
                };
                let entry = guard
                    .entry(full.to_ascii_lowercase())
                    .or_insert_with(|| (full, BTreeMap::new()));
                for item in &node.values {
                    if filter.is_value_protected(&item.name) {
                        entry.1.insert(item.name.clone(), item.clone());
                    }
                }
            }
        }

        Ok(())
    }
}

/// 真实 Windows HKCU 注册表后端（生产默认实现）
#[cfg(windows)]
#[derive(Default)]
pub struct WindowsRegistryBackend;

#[cfg(windows)]
impl WindowsRegistryBackend {
    pub fn new() -> Self {
        Self
    }

    fn capture_recursive(
        key: &winreg::RegKey,
        rel_path: &str,
        filter: &CompiledRegistryFilter,
        out: &mut Vec<RegistryKeyNode>,
    ) -> Result<(), VaultError> {
        if filter.is_subkey_excluded(rel_path) {
            return Ok(());
        }

        let mut values = Vec::new();
        for item in key.enum_values() {
            let (name, reg_val) = item.map_err(|e| VaultError::Registry(e.to_string()))?;
            if !filter.is_value_protected(&name) {
                continue;
            }
            if let Some(kind) = from_winreg_type(&reg_val.vtype) {
                values.push(RegistryValueItem {
                    name,
                    value_type: kind,
                    raw_bytes: reg_val.bytes,
                });
            }
        }
        out.push(RegistryKeyNode {
            subkey_rel: rel_path.to_string(),
            values,
        });

        for sub_res in key.enum_keys() {
            let sub_name = sub_res.map_err(|e| VaultError::Registry(e.to_string()))?;
            let child_rel = if rel_path.is_empty() {
                sub_name.clone()
            } else {
                format!("{rel_path}\\{sub_name}")
            };
            if filter.is_subkey_excluded(&child_rel) {
                continue;
            }
            if let Ok(child_key) = key.open_subkey(&sub_name) {
                Self::capture_recursive(&child_key, &child_rel, filter, out)?;
            }
        }
        Ok(())
    }

    fn clean_protected_values_recursive(
        key: &winreg::RegKey,
        rel_path: &str,
        filter: &CompiledRegistryFilter,
    ) -> Result<(), VaultError> {
        if filter.is_subkey_excluded(rel_path) {
            return Ok(());
        }
        let val_names: Vec<String> = key
            .enum_values()
            .filter_map(|r| r.ok().map(|(n, _)| n))
            .filter(|n| filter.is_value_protected(n))
            .collect();
        for name in val_names {
            let _ = key.delete_value(&name);
        }

        let sub_names: Vec<String> = key.enum_keys().filter_map(|r| r.ok()).collect();
        for sub_name in sub_names {
            let child_rel = if rel_path.is_empty() {
                sub_name.clone()
            } else {
                format!("{rel_path}\\{sub_name}")
            };
            if filter.is_subkey_excluded(&child_rel) {
                continue;
            }
            if let Ok(child_rw) = key.open_subkey_with_flags(
                &sub_name,
                winreg::enums::KEY_READ | winreg::enums::KEY_WRITE,
            ) {
                Self::clean_protected_values_recursive(&child_rw, &child_rel, filter)?;
            }
            // 若子键清理后已无任何值与子键，删除空子键
            if let Ok(child_ro) = key.open_subkey(&sub_name) {
                let has_vals = child_ro.enum_values().next().is_some();
                let has_subs = child_ro.enum_keys().next().is_some();
                drop(child_ro);
                if !has_vals && !has_subs {
                    let _ = key.delete_subkey(&sub_name);
                }
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
impl RegistryBackend for WindowsRegistryBackend {
    fn capture_subtree(
        &self,
        subkey: &str,
        rule: &RegistryScopeRule,
    ) -> Result<Option<RegistryTree>, VaultError> {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let root_clean = subkey.trim_matches('\\');
        let root_key = match hkcu.open_subkey(root_clean) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(VaultError::Registry(e.to_string())),
        };

        let filter = CompiledRegistryFilter::from_rule(rule);
        let mut keys = Vec::new();
        Self::capture_recursive(&root_key, "", &filter, &mut keys)?;
        let mut tree = RegistryTree {
            root_subkey: root_clean.to_string(),
            keys,
        };
        tree.canonicalize();
        Ok(Some(tree))
    }

    fn restore_subtree(
        &self,
        subkey: &str,
        target: Option<&RegistryTree>,
        rule: &RegistryScopeRule,
    ) -> Result<(), VaultError> {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let root_clean = subkey.trim_matches('\\');
        let filter = CompiledRegistryFilter::from_rule(rule);

        // 1. 先清理现存键下所有受保护值（绝不触碰 exclude_values / exclude_subkeys）
        if let Ok(existing_rw) = hkcu.open_subkey_with_flags(root_clean, KEY_READ | KEY_WRITE) {
            Self::clean_protected_values_recursive(&existing_rw, "", &filter)?;
        }

        // 2. 写入目标快照键值；若目标为空且清理后根键也已无任何键值与子键，删除空根键避免永久脏状态
        if let Some(tree) = target {
            for node in &tree.keys {
                if filter.is_subkey_excluded(&node.subkey_rel) {
                    continue;
                }
                let full_path = if node.subkey_rel.is_empty() {
                    root_clean.to_string()
                } else {
                    format!("{root_clean}\\{}", node.subkey_rel)
                };
                let (dest_key, _) = hkcu
                    .create_subkey(&full_path)
                    .map_err(|e| VaultError::Registry(format!("创建键 {full_path} 失败：{e}")))?;
                for item in &node.values {
                    if !filter.is_value_protected(&item.name) {
                        continue;
                    }
                    let rv = winreg::RegValue {
                        bytes: item.raw_bytes.clone(),
                        vtype: to_winreg_type(item.value_type),
                    };
                    dest_key
                        .set_raw_value(&item.name, &rv)
                        .map_err(|e| {
                            VaultError::Registry(format!(
                                "写入键 {full_path}\\{} 失败：{e}",
                                item.name
                            ))
                        })?;
                }
            }
        } else if let Ok(root_ro) = hkcu.open_subkey(root_clean) {
            let has_vals = root_ro.enum_values().next().is_some();
            let has_subs = root_ro.enum_keys().next().is_some();
            drop(root_ro);
            if !has_vals && !has_subs {
                let _ = hkcu.delete_subkey(root_clean);
            }
        }

        Ok(())
    }
}

#[cfg(windows)]
fn from_winreg_type(vtype: &winreg::enums::RegType) -> Option<RegValueKind> {
    use winreg::enums::RegType;
    match vtype {
        RegType::REG_NONE => Some(RegValueKind::None),
        RegType::REG_SZ => Some(RegValueKind::Sz),
        RegType::REG_EXPAND_SZ => Some(RegValueKind::ExpandSz),
        RegType::REG_BINARY => Some(RegValueKind::Binary),
        RegType::REG_DWORD => Some(RegValueKind::Dword),
        RegType::REG_DWORD_BIG_ENDIAN => Some(RegValueKind::DwordBigEndian),
        RegType::REG_MULTI_SZ => Some(RegValueKind::MultiSz),
        RegType::REG_QWORD => Some(RegValueKind::Qword),
        _ => None,
    }
}

#[cfg(windows)]
fn to_winreg_type(kind: RegValueKind) -> winreg::enums::RegType {
    use winreg::enums::RegType;
    match kind {
        RegValueKind::None => RegType::REG_NONE,
        RegValueKind::Sz => RegType::REG_SZ,
        RegValueKind::ExpandSz => RegType::REG_EXPAND_SZ,
        RegValueKind::Binary => RegType::REG_BINARY,
        RegValueKind::Dword => RegType::REG_DWORD,
        RegValueKind::DwordBigEndian => RegType::REG_DWORD_BIG_ENDIAN,
        RegValueKind::MultiSz => RegType::REG_MULTI_SZ,
        RegValueKind::Qword => RegType::REG_QWORD,
    }
}

pub fn default_registry_backend() -> Box<dyn RegistryBackend> {
    #[cfg(windows)]
    {
        Box::new(WindowsRegistryBackend::new())
    }
    #[cfg(not(windows))]
    {
        Box::new(InMemoryRegistryBackend::new())
    }
}
