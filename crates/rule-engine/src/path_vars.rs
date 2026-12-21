use crate::error::RuleEngineError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PathVar {
    GameRoot,
    WinAppData,
    WinLocalAppData,
    WinLocalAppDataLow,
    WinDocuments,
    WinPublicDocuments,
    WinSavedGames,
    WinProgramData,
    SteamUserData,
    SteamId,
    Hkcu,
}

impl PathVar {
    pub const fn placeholder(self) -> &'static str {
        match self {
            Self::GameRoot => "<gameRoot>",
            Self::WinAppData => "<winAppData>",
            Self::WinLocalAppData => "<winLocalAppData>",
            Self::WinLocalAppDataLow => "<winLocalAppDataLow>",
            Self::WinDocuments => "<winDocuments>",
            Self::WinPublicDocuments => "<winPublicDocuments>",
            Self::WinSavedGames => "<winSavedGames>",
            Self::WinProgramData => "<winProgramData>",
            Self::SteamUserData => "<steamUserData>",
            Self::SteamId => "<steamId>",
            Self::Hkcu => "<hkcu>",
        }
    }

    pub fn from_placeholder(token: &str) -> Option<Self> {
        match token {
            "<gameRoot>" | "<base>" => Some(Self::GameRoot),
            "<winAppData>" => Some(Self::WinAppData),
            "<winLocalAppData>" => Some(Self::WinLocalAppData),
            "<winLocalAppDataLow>" => Some(Self::WinLocalAppDataLow),
            "<winDocuments>" => Some(Self::WinDocuments),
            "<winPublicDocuments>" => Some(Self::WinPublicDocuments),
            "<winSavedGames>" => Some(Self::WinSavedGames),
            "<winProgramData>" => Some(Self::WinProgramData),
            "<steamUserData>" => Some(Self::SteamUserData),
            "<steamId>" | "<storeUserId>" => Some(Self::SteamId),
            "<hkcu>" | "HKEY_CURRENT_USER" | "HKCU" => Some(Self::Hkcu),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SteamIdConfig {
    pub primary_steam3_id: Option<String>,
    pub primary_steam64_id: Option<String>,
    #[serde(default)]
    pub emulator_fallback_ids: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct MachinePathContext {
    pub known_roots: HashMap<PathVar, PathBuf>,
    pub steam_ids: SteamIdConfig,
}

impl MachinePathContext {
    /// 检测当前宿主机真实 Windows KnownFolders 与 Steam userdata 目录。
    pub fn detect_host() -> Self {
        let mut known_roots = HashMap::new();
        let mut steam_ids = SteamIdConfig {
            primary_steam3_id: None,
            primary_steam64_id: None,
            emulator_fallback_ids: vec!["76561197960287930".to_string()],
        };

        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::Shell::{
                FOLDERID_Documents, FOLDERID_LocalAppData, FOLDERID_LocalAppDataLow,
                FOLDERID_ProgramData, FOLDERID_PublicDocuments, FOLDERID_RoamingAppData,
                FOLDERID_SavedGames,
            };
            if let Some(p) = known_folder(&FOLDERID_RoamingAppData) {
                known_roots.insert(PathVar::WinAppData, p);
            }
            if let Some(p) = known_folder(&FOLDERID_LocalAppData) {
                known_roots.insert(PathVar::WinLocalAppData, p);
            }
            if let Some(p) = known_folder(&FOLDERID_LocalAppDataLow) {
                known_roots.insert(PathVar::WinLocalAppDataLow, p);
            }
            if let Some(p) = known_folder(&FOLDERID_Documents) {
                known_roots.insert(PathVar::WinDocuments, p);
            }
            if let Some(p) = known_folder(&FOLDERID_PublicDocuments) {
                known_roots.insert(PathVar::WinPublicDocuments, p);
            }
            if let Some(p) = known_folder(&FOLDERID_SavedGames) {
                known_roots.insert(PathVar::WinSavedGames, p);
            }
            if let Some(p) = known_folder(&FOLDERID_ProgramData) {
                known_roots.insert(PathVar::WinProgramData, p);
            }
            if let Some((userdata, active_steam3)) = detect_windows_steam_paths() {
                known_roots.insert(PathVar::SteamUserData, userdata);
                if let Some(id3) = active_steam3 {
                    if let Ok(parsed) = id3.parse::<u64>() {
                        steam_ids.primary_steam64_id = Some((parsed + 76561197960265728).to_string());
                    }
                    steam_ids.primary_steam3_id = Some(id3);
                }
            }
        }

        // 环境变量兜底（便于非 Windows 或定制测试环境）
        for (var, env_key) in [
            (PathVar::WinAppData, "APPDATA"),
            (PathVar::WinLocalAppData, "LOCALAPPDATA"),
            (PathVar::WinProgramData, "PROGRAMDATA"),
        ] {
            if let std::collections::hash_map::Entry::Vacant(e) = known_roots.entry(var) {
                if let Ok(v) = std::env::var(env_key) {
                    e.insert(PathBuf::from(v));
                }
            }
        }

        Self {
            known_roots,
            steam_ids,
        }
    }

    pub fn with_root(mut self, var: PathVar, path: impl Into<PathBuf>) -> Self {
        self.known_roots.insert(var, path.into());
        self
    }

    pub fn with_steam_ids(mut self, steam_ids: SteamIdConfig) -> Self {
        self.steam_ids = steam_ids;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryHive {
    Hkcu,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPath {
    pub canonical_root: PathBuf,
    pub used_vars: Vec<PathVar>,
    pub resolved_steam_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRegistryPath {
    pub hive: RegistryHive,
    pub subkey: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateCandidate {
    pub template: String,
    pub used_vars: Vec<PathVar>,
    pub detected_steam_id: Option<String>,
}

pub trait PathResolver: Send + Sync {
    fn resolve_file_template(
        &self,
        template: &str,
        game_root: &Path,
        game_steam_id_override: Option<&str>,
    ) -> Result<ResolvedPath, RuleEngineError>;

    fn resolve_registry_template(
        &self,
        template: &str,
    ) -> Result<ResolvedRegistryPath, RuleEngineError>;

    fn canonicalize_to_template(
        &self,
        absolute_path: &Path,
        game_root: &Path,
    ) -> TemplateCandidate;

    fn context(&self) -> &MachinePathContext;
}

#[derive(Debug, Clone)]
pub struct DefaultPathResolver {
    context: MachinePathContext,
}

impl DefaultPathResolver {
    pub fn new(context: MachinePathContext) -> Self {
        Self { context }
    }

    pub fn host() -> Self {
        Self::new(MachinePathContext::detect_host())
    }

    fn resolve_steam_id(
        &self,
        parent_dir: Option<&Path>,
        game_steam_id_override: Option<&str>,
        prefer_steam64: bool,
    ) -> Option<String> {
        if let Some(id) = game_steam_id_override.filter(|s| !s.trim().is_empty()) {
            return Some(id.trim().to_string());
        }
        // 如果父目录已存在且其中有唯一合法 Steam 数字子目录，优先匹配本机真实存在的账号目录；
        // 若存在多个真实 Steam 账号目录且无 primary ID，绝不退化到破解模拟器 ID，避免串号或建空目录。
        if let Some(dir) = parent_dir {
            let numeric_dirs = list_numeric_steam_subdirs(dir);
            if numeric_dirs.len() == 1 {
                return numeric_dirs.into_iter().next();
            }
            if numeric_dirs.len() > 1 {
                if let Some(id) = self.context.steam_ids.primary_steam64_id.as_ref().filter(|id| {
                    prefer_steam64 && numeric_dirs.iter().any(|d| d == *id)
                }) {
                    return Some(id.clone());
                }
                if let Some(id) = self.context.steam_ids.primary_steam3_id.as_ref().filter(|id| {
                    numeric_dirs.iter().any(|d| d == *id)
                }) {
                    return Some(id.clone());
                }
                return None;
            }
        }
        if prefer_steam64 {
            if let Some(id) = &self.context.steam_ids.primary_steam64_id {
                return Some(id.clone());
            }
            if let Some(id) = &self.context.steam_ids.primary_steam3_id {
                return Some(id.clone());
            }
        } else {
            if let Some(id) = &self.context.steam_ids.primary_steam3_id {
                return Some(id.clone());
            }
            if let Some(id) = &self.context.steam_ids.primary_steam64_id {
                return Some(id.clone());
            }
        }
        self.context.steam_ids.emulator_fallback_ids.first().cloned()
    }
}

impl PathResolver for DefaultPathResolver {
    fn resolve_file_template(
        &self,
        template: &str,
        game_root: &Path,
        game_steam_id_override: Option<&str>,
    ) -> Result<ResolvedPath, RuleEngineError> {
        let trimmed = template.trim();
        if trimmed.is_empty() {
            return Err(RuleEngineError::InvalidPathTemplate {
                template: template.to_string(),
                reason: "模板不能为空".to_string(),
            });
        }
        if trimmed.contains("${") {
            return Err(RuleEngineError::InvalidPathTemplate {
                template: template.to_string(),
                reason: "存在未展开的插件变量".to_string(),
            });
        }

        let normalized = trimmed.replace('\\', "/");
        let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return Err(RuleEngineError::InvalidPathTemplate {
                template: template.to_string(),
                reason: "模板缺少有效路径段".to_string(),
            });
        }

        let mut used_vars = Vec::new();
        let mut resolved_steam_id = None;
        let mut base_path: PathBuf;
        let start_idx: usize;

        if let Some(first_var) = PathVar::from_placeholder(segments[0]) {
            if first_var == PathVar::Hkcu || first_var == PathVar::SteamId {
                return Err(RuleEngineError::InvalidPathTemplate {
                    template: template.to_string(),
                    reason: format!("文件路径不能以 {} 开头", segments[0]),
                });
            }
            used_vars.push(first_var);
            base_path = if first_var == PathVar::GameRoot {
                strip_verbatim_prefix(game_root)
            } else {
                self.context
                    .known_roots
                    .get(&first_var)
                    .cloned()
                    .ok_or_else(|| RuleEngineError::MissingVariable {
                        var: first_var.placeholder().to_string(),
                        template: template.to_string(),
                    })?
            };
            start_idx = 1;
        } else if segments[0].starts_with('<') && segments[0].ends_with('>') {
            return Err(RuleEngineError::InvalidPathTemplate {
                template: template.to_string(),
                reason: format!("不支持的路径变量占位符：{}", segments[0]),
            });
        } else {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                // 允许直接传入绝对路径（例如手动指定盘符目录）
                validate_no_parent_traversal(&p, template)?;
                return Ok(ResolvedPath {
                    canonical_root: strip_verbatim_prefix(&p),
                    used_vars,
                    resolved_steam_id: None,
                });
            }
            // 拒绝无根盘符相对路径（如 `C:foo`）或 UNC 残缺路径
            if segments[0].contains(':') || trimmed.starts_with('\\') || trimmed.starts_with('/') {
                return Err(RuleEngineError::InvalidPathTemplate {
                    template: template.to_string(),
                    reason: "非变量路径必须是绝对路径或游戏目录相对路径（如 GameSave）".to_string(),
                });
            }
            // 干净的相对路径（如 `GameSave`、`./save`、`risohiki_data/savedata`）自动按 `<gameRoot>` 展开
            used_vars.push(PathVar::GameRoot);
            base_path = strip_verbatim_prefix(game_root);
            start_idx = 0;
        }

        let base_root_guard = base_path.clone();
        let prefer_steam64 = !used_vars.contains(&PathVar::SteamUserData);

        for seg in &segments[start_idx..] {
            if *seg == "." {
                continue;
            }
            if *seg == ".." {
                return Err(RuleEngineError::UnsafePath {
                    path: template.to_string(),
                    reason: "模板中禁止使用 `..` 路径遍历".to_string(),
                });
            }
            if let Some(PathVar::SteamId) = PathVar::from_placeholder(seg) {
                let id = self
                    .resolve_steam_id(Some(&base_path), game_steam_id_override, prefer_steam64)
                    .ok_or_else(|| RuleEngineError::MissingVariable {
                        var: PathVar::SteamId.placeholder().to_string(),
                        template: template.to_string(),
                    })?;
                if !is_safe_single_segment(&id) {
                    return Err(RuleEngineError::UnsafePath {
                        path: id,
                        reason: "steamId 包含非法路径字符".to_string(),
                    });
                }
                used_vars.push(PathVar::SteamId);
                resolved_steam_id = Some(id.clone());
                base_path.push(id);
            } else if seg.starts_with('<') && seg.ends_with('>') {
                return Err(RuleEngineError::InvalidPathTemplate {
                    template: template.to_string(),
                    reason: format!("不支持的中间变量占位符：{seg}"),
                });
            } else {
                base_path.push(seg);
            }
        }

        // 确保展开结果仍严格位于基础根之内
        if !path_starts_with_ci(&base_path, &base_root_guard) {
            return Err(RuleEngineError::UnsafePath {
                path: base_path.display().to_string(),
                reason: "展开结果越出基础根目录边界".to_string(),
            });
        }

        Ok(ResolvedPath {
            canonical_root: base_path,
            used_vars,
            resolved_steam_id,
        })
    }

    fn resolve_registry_template(
        &self,
        template: &str,
    ) -> Result<ResolvedRegistryPath, RuleEngineError> {
        let trimmed = template.trim();
        if trimmed.is_empty() {
            return Err(RuleEngineError::UnsafeRegistryPath {
                path: template.to_string(),
                reason: "注册表路径不能为空".to_string(),
            });
        }
        if trimmed.contains("${") {
            return Err(RuleEngineError::InvalidPathTemplate {
                template: template.to_string(),
                reason: "存在未展开的插件变量".to_string(),
            });
        }

        let unified = trimmed.replace('/', "\\");
        let parts: Vec<&str> = unified.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            return Err(RuleEngineError::UnsafeRegistryPath {
                path: template.to_string(),
                reason: "注册表路径无效".to_string(),
            });
        }

        let hive = match parts[0].to_ascii_uppercase().as_str() {
            "<HKCU>" | "HKEY_CURRENT_USER" | "HKCU" => RegistryHive::Hkcu,
            other => {
                return Err(RuleEngineError::UnsafeRegistryPath {
                    path: template.to_string(),
                    reason: format!("仅允许操作 HKEY_CURRENT_USER，拒绝访问 {other}"),
                });
            }
        };

        let sub_parts = &parts[1..];
        if sub_parts.len() < 2 {
            return Err(RuleEngineError::UnsafeRegistryPath {
                path: template.to_string(),
                reason: "注册表保护范围过宽，子键深度至少需 >= 2 段（如 Software\\Vendor\\Game）"
                    .to_string(),
            });
        }

        for part in sub_parts {
            if *part == "." || *part == ".." {
                return Err(RuleEngineError::UnsafeRegistryPath {
                    path: template.to_string(),
                    reason: "注册表路径禁止包含 `.` 或 `..`".to_string(),
                });
            }
        }

        let subkey = sub_parts.join("\\");
        let lower = subkey.to_ascii_lowercase();
        const FORBIDDEN_PREFIXES: &[&str] = &[
            "software\\microsoft\\windows",
            "software\\microsoft\\windows nt",
            "software\\classes",
            "software\\policies",
            "environment",
            "control panel",
            "keyboard layout",
            "system",
        ];
        if FORBIDDEN_PREFIXES
            .iter()
            .any(|p| lower == *p || lower.starts_with(&format!("{p}\\")))
        {
            return Err(RuleEngineError::UnsafeRegistryPath {
                path: template.to_string(),
                reason: "命中受保护系统注册表黑名单".to_string(),
            });
        }

        Ok(ResolvedRegistryPath { hive, subkey })
    }

    fn canonicalize_to_template(
        &self,
        absolute_path: &Path,
        game_root: &Path,
    ) -> TemplateCandidate {
        let target = strip_verbatim_prefix(absolute_path);
        let clean_game_root = strip_verbatim_prefix(game_root);

        // 收集所有候选根并按路径长度降序匹配（最长前缀优先，避免 WinLocalAppData 抢占 WinLocalAppDataLow 等）
        let mut candidates: Vec<(PathVar, PathBuf)> = self
            .context
            .known_roots
            .iter()
            .map(|(k, v)| (*k, strip_verbatim_prefix(v)))
            .collect();
        candidates.push((PathVar::GameRoot, clean_game_root));
        candidates.sort_by(|a, b| {
            normalize_for_compare(&b.1)
                .len()
                .cmp(&normalize_for_compare(&a.1).len())
        });

        for (var, root) in candidates {
            if let Some(rel) = strip_prefix_ci(&target, &root) {
                let mut used_vars = vec![var];
                let mut detected_steam_id = None;
                let mut rel_segments: Vec<String> = rel
                    .components()
                    .filter_map(|c| match c {
                        Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect();

                // 抽象 `<steamUserData>/<numeric_id>` 或知名 Steam64/Steam3 目录为 `<steamId>`
                if var == PathVar::SteamUserData {
                    if let Some(first) = rel_segments.first_mut() {
                        if is_numeric_steam_id(first) {
                            detected_steam_id = Some(first.clone());
                            *first = PathVar::SteamId.placeholder().to_string();
                            used_vars.push(PathVar::SteamId);
                        }
                    }
                } else {
                    for seg in &mut rel_segments {
                        if self.is_known_steam_id_segment(seg) {
                            detected_steam_id = Some(seg.clone());
                            *seg = PathVar::SteamId.placeholder().to_string();
                            used_vars.push(PathVar::SteamId);
                            break;
                        }
                    }
                }

                let template = if rel_segments.is_empty() {
                    var.placeholder().to_string()
                } else {
                    format!("{}/{}", var.placeholder(), rel_segments.join("/"))
                };

                return TemplateCandidate {
                    template,
                    used_vars,
                    detected_steam_id,
                };
            }
        }

        TemplateCandidate {
            template: target.to_string_lossy().replace('\\', "/"),
            used_vars: Vec::new(),
            detected_steam_id: None,
        }
    }

    fn context(&self) -> &MachinePathContext {
        &self.context
    }
}

impl DefaultPathResolver {
    fn is_known_steam_id_segment(&self, seg: &str) -> bool {
        if let Some(id) = &self.context.steam_ids.primary_steam64_id {
            if seg == id {
                return true;
            }
        }
        if let Some(id) = &self.context.steam_ids.primary_steam3_id {
            if seg == id && seg.len() >= 6 {
                return true;
            }
        }
        if self
            .context
            .steam_ids
            .emulator_fallback_ids
            .iter()
            .any(|id| id == seg)
        {
            return true;
        }
        // 标准 Steam64 ID 恒为 17 位且以 7656119 开头
        seg.len() == 17 && seg.starts_with("7656119") && seg.bytes().all(|b| b.is_ascii_digit())
    }
}

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{stripped}"));
    }
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path.to_path_buf()
}

pub fn normalize_for_compare(path: &Path) -> String {
    let clean = strip_verbatim_prefix(path);
    let raw = clean.to_string_lossy().replace('\\', "/");
    let (prefix, rest) = if raw.len() >= 2 && raw.as_bytes()[1] == b':' {
        (raw[..2].to_ascii_lowercase(), raw[2..].trim_start_matches('/'))
    } else if let Some(unc) = raw.strip_prefix("//") {
        ("//".to_string(), unc)
    } else if let Some(rooted) = raw.strip_prefix('/') {
        ("/".to_string(), rooted)
    } else {
        (String::new(), raw.as_str())
    };

    let mut stack: Vec<String> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(last) = stack.last() {
                    if last != ".." {
                        stack.pop();
                    } else {
                        stack.push("..".to_string());
                    }
                } else if prefix.is_empty() {
                    stack.push("..".to_string());
                }
            }
            other => stack.push(other.to_ascii_lowercase()),
        }
    }

    if prefix == "/" {
        format!("/{}", stack.join("/"))
    } else if prefix == "//" {
        format!("//{}", stack.join("/"))
    } else if !prefix.is_empty() {
        if stack.is_empty() {
            prefix
        } else {
            format!("{prefix}/{}", stack.join("/"))
        }
    } else {
        stack.join("/")
    }
}

pub fn path_starts_with_ci(path: &Path, base: &Path) -> bool {
    let p = normalize_for_compare(path);
    let b = normalize_for_compare(base);
    if b.is_empty() {
        return false;
    }
    p == b || p.starts_with(&format!("{b}/"))
}

pub fn strip_prefix_ci(path: &Path, base: &Path) -> Option<PathBuf> {
    if path.components().any(|c| matches!(c, Component::ParentDir))
        || base.components().any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    if !path_starts_with_ci(path, base) {
        return None;
    }
    let clean_p = strip_verbatim_prefix(path);
    let clean_b = strip_verbatim_prefix(base);
    let p_str = clean_p
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    let b_str = clean_b
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if p_str.len() < b_str.len() || !p_str[..b_str.len()].eq_ignore_ascii_case(&b_str) {
        let p_norm = normalize_for_compare(path);
        let b_norm = normalize_for_compare(base);
        let rest = p_norm.get(b_norm.len()..)?.trim_start_matches('/');
        return Some(PathBuf::from(rest));
    }
    let rest = p_str.get(b_str.len()..)?.trim_start_matches('/');
    Some(PathBuf::from(rest))
}

fn validate_no_parent_traversal(path: &Path, original: &str) -> Result<(), RuleEngineError> {
    for c in path.components() {
        if matches!(c, Component::ParentDir) {
            return Err(RuleEngineError::UnsafePath {
                path: original.to_string(),
                reason: "路径中禁止包含 `..`".to_string(),
            });
        }
    }
    Ok(())
}

fn is_safe_single_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0'])
}

fn is_numeric_steam_id(seg: &str) -> bool {
    (5..=20).contains(&seg.len()) && seg.bytes().all(|b| b.is_ascii_digit())
}

fn list_numeric_steam_subdirs(parent: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut numeric = Vec::new();
    for entry in entries.flatten() {
        if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_numeric_steam_id(&name) {
                numeric.push(name);
            }
        }
    }
    numeric.sort();
    numeric
}

fn detect_single_numeric_subdir(parent: &Path) -> Option<String> {
    let numeric = list_numeric_steam_subdirs(parent);
    if numeric.len() == 1 {
        numeric.into_iter().next()
    } else {
        None
    }
}

#[cfg(windows)]
fn known_folder(folder_id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

    let mut raw_ptr: *mut u16 = std::ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(folder_id, 0, std::ptr::null_mut(), &mut raw_ptr) };
    if hr != 0 || raw_ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while *raw_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(raw_ptr, len);
        let os = OsString::from_wide(slice);
        CoTaskMemFree(raw_ptr.cast());
        Some(PathBuf::from(os))
    }
}

#[cfg(windows)]
fn detect_windows_steam_paths() -> Option<(PathBuf, Option<String>)> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let steam_key = hkcu.open_subkey("Software\\Valve\\Steam").ok()?;
    let steam_path: String = steam_key.get_value("SteamPath").ok()?;
    let userdata = PathBuf::from(steam_path).join("userdata");
    let active_user = hkcu
        .open_subkey("Software\\Valve\\Steam\\ActiveProcess")
        .ok()
        .and_then(|k| k.get_value::<u32, _>("ActiveUser").ok())
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
        .or_else(|| detect_single_numeric_subdir(&userdata));
    Some((userdata, active_user))
}
