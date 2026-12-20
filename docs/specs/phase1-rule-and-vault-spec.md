# Phase 1 子系统接口规格：`rule-engine` & `save-vault`

> **所属基线**：[next-gen-save-architecture.md](../next-gen-save-architecture.md)  
> **覆盖 Crate**：`crates/rule-engine`、`crates/save-vault`、`crates/cli`（Phase 1 验收入口）  
> **目标**：完成无头核心引擎的精确类型契约、规则格式、SQLite DDL、Hybrid CAS 二进制格式、注册表快照协议与原子恢复流程。

---

## 1. 跨机路径与变量解析契约（`rule-engine::path_vars`）

### 1.1 标准变量枚举与平台上下文

所有持久化的存档规则（不论来自 L0、L1、L2/L3 还是用户手动编辑）均不得直接持久化写死盘符或用户名，必须统一归一为以下模板变量：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PathVar {
    GameRoot,           // <gameRoot>
    WinAppData,         // <winAppData>         FOLDERID_RoamingAppData
    WinLocalAppData,    // <winLocalAppData>    FOLDERID_LocalAppData
    WinLocalAppDataLow, // <winLocalAppDataLow> FOLDERID_LocalAppDataLow
    WinDocuments,       // <winDocuments>       FOLDERID_Documents
    WinPublicDocuments, // <winPublicDocuments> FOLDERID_PublicDocuments
    WinSavedGames,      // <winSavedGames>      FOLDERID_SavedGames
    WinProgramData,     // <winProgramData>     FOLDERID_ProgramData
    SteamUserData,      // <steamUserData>      Steam\userdata 根路径
    SteamId,            // <steamId>            本机 Steam3/Steam64 或模拟层用户 ID 占位
    Hkcu,               // <hkcu>               HKEY_CURRENT_USER
}

#[derive(Debug, Clone)]
pub struct MachinePathContext {
    pub known_roots: HashMap<PathVar, PathBuf>,
    /// 本机已配置的 Steam/模拟层账号 ID 映射（按平台类型与优先级排列）
    pub steam_ids: SteamIdConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteamIdConfig {
    /// 正版 Steam 主账号 Steam3 ID（如 "123456789"）
    pub primary_steam3_id: Option<String>,
    /// 正版 Steam 主账号 Steam64 ID（如 "76561198083722517"）
    pub primary_steam64_id: Option<String>,
    /// 常见模拟层固定 ID（如 Goldberg 默认 "76561197960287930"）
    pub emulator_fallback_ids: Vec<String>,
}
```

### 1.2 解析器核心 Trait 与安全约束

```rust
pub trait PathResolver: Send + Sync {
    /// 将模板路径（如 `<winAppData>/Game/<steamId>`）展开为本机真实路径集合。
    /// 若包含 `<steamId>`，按 `game_override` > `primary_steam3/64` > 目录扫描兜底的顺序解析。
    fn resolve_file_template(
        &self,
        template: &str,
        game_root: &Path,
        game_steam_id_override: Option<&str>,
    ) -> Result<ResolvedPath, RuleEngineError>;

    /// 将注册表模板路径（如 `<hkcu>\Software\Studio\Game`）解析为 `(Hive, SubKey)`。
    /// 安全硬约束：仅允许 `HKEY_CURRENT_USER`，拒绝 `HKLM`/`HKCR` 写操作。
    fn resolve_registry_template(
        &self,
        template: &str,
    ) -> Result<ResolvedRegistryPath, RuleEngineError>;

    /// 反向归一化：将本机绝对路径转为最长前缀匹配的变量模板（供 L2/L3 产出规则使用）。
    /// 自动识别 `<steamUserData>/<numeric_id>` 并抽象为 `<steamUserData>/<steamId>`。
    fn canonicalize_to_template(
        &self,
        absolute_path: &Path,
        game_root: &Path,
    ) -> TemplateCandidate;
}

#[derive(Debug, Clone)]
pub struct ResolvedPath {
    pub canonical_root: PathBuf,
    pub used_vars: Vec<PathVar>,
    pub resolved_steam_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedRegistryPath {
    pub hive: RegistryHive, // 当前版本仅开放 Hkcu
    pub subkey: String,     // 无前导/尾随反斜杠的规范路径，如 "Software\\Studio\\Game"
}
```

**路径安全硬不变量**：
- 禁止模板展开后包含 `..` 路径遍历跳出展开根；
- 禁止注册表根直接指向 `<hkcu>` 或 `<hkcu>\Software` 顶层（最小深度要求 ≥ 2 段子键，如 `Software\<Vendor>\<App>` 或 `Software\<App>` 且不在系统黑名单内）；
- 所有 Windows 路径比较统一做 `strip_verbatim_prefix` + 正斜杠归一化 + ASCII 大小写不敏感键。

---

## 2. 规则数据模型与 Ludusavi 兼容格式（`rule-engine::model`）

### 2.1 规范化存档规则结构

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveRuleDocument {
    pub schema_version: u32,                // 当前固定为 2
    pub game_id: String,
    pub source: RuleSource,
    pub confidence: u8,                     // 0..=100
    #[serde(default)]
    pub steam_id_format: Option<SteamIdFormat>, // Steam3 | Steam64 | Hex
    pub scopes: Vec<ScopeRule>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    Manifest,
    EnginePlugin,
    EtwLearned,
    UserManual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteamIdFormat {
    Steam3,
    Steam64,
    Hex,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScopeRule {
    File(FileScopeRule),
    Registry(RegistryScopeRule),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileScopeRule {
    pub id: String,                         // 同文档内稳定唯一短 ID，如 "main-saves"
    pub root: String,                       // 含变量占位符的目录根，如 "<winAppData>/Studio/Game"
    pub policy: FileScopePolicy,
    #[serde(default)]
    pub include: Vec<String>,               // 相对 glob（policy=include_globs）或精确相对路径（policy=explicit_files）
    #[serde(default)]
    pub exclude: Vec<String>,               // 相对 glob 排除，如 "**/*.log", "**/Crashpad/**"
    #[serde(default = "default_max_file_bytes")]
    pub max_file_bytes: u64,                // 默认 64 MiB 单文件熔断
    #[serde(default = "default_max_file_count")]
    pub max_file_count: usize,              // 默认 2,000 单范围文件数熔断
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileScopePolicy {
    /// 仅保护 `include` 中列出的精确相对路径（共享根目录兜底模式）
    ExplicitFiles,
    /// 保护 `include` 中 glob 匹配且未命中 `exclude` 的文件
    IncludeGlobs,
    /// 保护整个子树中未命中 `exclude` 且未超熔断上限的所有文件（仅限游戏专属目录）
    WholeSubtree,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryScopeRule {
    pub id: String,
    pub root: String,                       // 如 "<hkcu>\\Software\\Studio\\Game"
    #[serde(default)]
    pub include_values: Vec<String>,        // 空表示整个子树（受 exclude_values 过滤）
    #[serde(default)]
    pub exclude_values: Vec<String>,        // glob 匹配值名，如 "Screenmanager *"
    #[serde(default)]
    pub exclude_subkeys: Vec<String>,
}
```

### 2.2 Ludusavi YAML 双向互操作契约

```rust
pub trait LudusaviCodec {
    /// 将 Ludusavi 单条游戏 manifest 词条转换为内部 `SaveRuleDocument`
    fn from_ludusavi_entry(
        game_id: &str,
        entry: &LudusaviGameEntry,
    ) -> Result<SaveRuleDocument, RuleEngineError>;

    /// 将内部 `SaveRuleDocument`（含 L2/L3 学到的规则）导出为标准 Ludusavi 兼容 YAML，便于分享/回馈社区
    fn to_ludusavi_yaml(doc: &SaveRuleDocument) -> Result<String, RuleEngineError>;
}
```

---

## 3. L0 知识库与 L1 YAML 引擎插件接口（`rule-engine::recognition`）

### 3.1 游戏探查输入（只读零拷贝）

```rust
#[derive(Debug, Clone)]
pub struct GameProbeInput {
    pub install_root: PathBuf,
    pub executable_rel: PathBuf,
    pub display_name: Option<String>,
    pub platform_source: PlatformSource,
    pub platform_app_id: Option<String>,    // Steam AppID / GOG ID / Epic CatalogItemId
}

#[derive(Debug, Clone)]
pub struct RecognitionOutcome {
    pub tier: RecognitionTier,              // L0Manifest | L1EnginePlugin | Unresolved
    pub confidence: u8,                     // >= 85 允许零打扰免学习直接激活
    pub rule: Option<SaveRuleDocument>,
    pub candidates_for_etw: Vec<String>,    // 置信度不足时透传给 L2 ETW 作为加权先验目录
    pub explanations: Vec<String>,          // 中文可读的命中依据
}
```

### 3.2 L0：Ludusavi Manifest 二进制索引与在线增量更新

```rust
pub struct CompiledManifestIndex {
    pub schema_version: u32,
    pub upstream_etag: Option<String>,
    pub compiled_at: i64,
    pub by_steam_id: HashMap<u32, Vec<u32>>,            // SteamAppId -> entry_indices
    pub by_gog_id: HashMap<u64, Vec<u32>>,              // GogId -> entry_indices
    pub by_norm_title: HashMap<String, Vec<u32>>,       // 归一化游戏名 -> entry_indices
    pub entries: Vec<LudusaviGameEntry>,
}

#[async_trait]
pub trait ManifestRepository: Send + Sync {
    /// 启动时加载本地缓存 `manifest.bin`，若不存在则解压内嵌基线
    fn load_index(&self) -> Result<Arc<CompiledManifestIndex>, RuleEngineError>;

    /// 在线增量检查（If-None-Match ETag），有更新时原子编译并替换 `manifest.bin`
    async fn refresh_from_upstream(&self, url: &str) -> Result<ManifestRefreshStatus, RuleEngineError>;
}
```

**L0 匹配与消歧规则**：
1. **精确 ID 通道（置信度 95）**：`platform_app_id`（或安装目录内 `steam_appid.txt` / `goggame-*.info`）命中且对应词条含有效 `save` 标签路径。
2. **元数据 + 存在性验真通道（置信度 80~90）**：无平台 ID 时，解析 PE `ProductName`/`CompanyName` 与安装目录名查 `by_norm_title`；若唯一候选且其映射路径在磁盘/注册表已存在 → 置信度 90；若目录尚未创建（全新未启动游戏）且名称唯一无重名歧义 → 置信度 85；若存在多个同名歧义词条 → 降级交由 L1/L2，绝不盲猜。

### 3.3 L1：声明式 YAML 引擎插件 DSL 规格

```rust
#[derive(Debug, Clone, Deserialize)]
pub struct EnginePluginSpec {
    pub id: String,
    pub display_name: String,
    pub priority: u16,                      // 数值越大优先级越高（如模拟层 90 > 通用引擎 70）
    pub detect: DetectCondition,
    #[serde(default)]
    pub extractors: Vec<ExtractorSpec>,
    pub candidate_scopes: Vec<PluginScopeTemplate>,
    /// 静态命中后是否可直接跳过 L2（如明确定位到独占子目录时为 true）
    #[serde(default)]
    pub direct_activate_if_exists: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DetectCondition {
    #[serde(default)]
    pub any_glob: Vec<String>,
    #[serde(default)]
    pub all_glob: Vec<String>,
    #[serde(default)]
    pub none_glob: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtractorSpec {
    UnityGlobalGameManagers { source_glob: String, company_var: String, product_var: String },
    GodotProjectConfig { source_glob: String, name_var: String, custom_dir_var: String },
    IniKey { source_glob: String, section: Option<String>, key: String, output: String },
    JsonPointer { source_glob: String, pointer: String, output: String },
    TextTrim { source_glob: String, output: String },
    RegexCapture { source_glob: String, pattern: String, group: usize, output: String },
    PeVersionInfo { company_var: Option<String>, product_var: Option<String> },
    DirName { output: String },
}
```

**内置提取器安全边界**：
- 所有文件读取强制单文件上限 **16 MiB**（防止大包体 `.pak` 误匹配导致 OOM）；
- Glob 扫描最大深度 4 层、单目录最多遍历 4,000 项，确保单款游戏 L1 静态识别耗时 **< 30 ms**。

---

## 4. SQLite (WAL) 与 Hybrid CAS 存储引擎规格（`save-vault`）

### 4.1 SQLite 连接配置与迁移策略

打开 `vault.db` 时必须按顺序执行：
```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = FULL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA temp_store = MEMORY;
```
- 采用前向版本表 `schema_migrations(version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL)`，每次迁移包裹在单事务中。
- 完整业务表遵循架构总览第 5.2 节 DDL（`games`, `save_rules`, `snapshots`, `branches`, `cas_objects`, `sync_remotes`, `sync_refs`；并在 `games` 表预留可空列 `steam_id_override TEXT` 供 Phase 3 跨机/模拟层账号重映射记忆），额外增加 Phase 2 自适应队列与操作审计两张表：

```sql
-- 自适应学习增量发现队列（Phase 2 持续监测新槽位/DLC 路径时写入）
CREATE TABLE rule_suggestions (
    suggestion_id    TEXT PRIMARY KEY,
    game_id          TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    session_id       TEXT NOT NULL,
    proposed_yaml    TEXT NOT NULL,
    summary_json     TEXT NOT NULL,     -- 人类可读变更摘要 + 打分因子
    status           TEXT NOT NULL DEFAULT 'pending', -- pending | accepted | dismissed
    created_at       INTEGER NOT NULL
);

-- 恢复/切分支写前日志（崩溃自愈：启动时扫描 unfinished 记录并完成清扫/提示）
CREATE TABLE pending_operations (
    op_id            TEXT PRIMARY KEY,
    game_id          TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    op_kind          TEXT NOT NULL,     -- restore | switch_branch | cloud_pull
    pre_snapshot_id  TEXT NOT NULL,
    target_snapshot  TEXT NOT NULL,
    staging_dir      TEXT NOT NULL,
    created_at       INTEGER NOT NULL
);
```

### 4.2 Hybrid CAS 二进制对象与清单格式

1. **对象路径**：`<VaultRoot>/objects/<hash[0..2]>/<hash>.zst`（`<hash>` 为 64 位小写十六进制 BLAKE3）。
2. **分块阈值与参数**：
   - `INLINE_WHOLE_FILE_MAX = 4 * 1024 * 1024`（4 MiB）；
   - `file_size <= 4 MiB` → 整文件计算 BLAKE3，Zstd(level = 3) 压缩写入单对象（`kind = whole_file`）；
   - `file_size > 4 MiB` → 使用 `fastcdc::v2020::FastCDC`（`min_size = 256 KiB, avg_size = 1 MiB, max_size = 4 MiB`），每块独立计算 BLAKE3 并 Zstd 写入（`kind = chunk`）；再把块序列序列化为规范化 `ChunkList` 存入对象（`kind = chunk_list`）。
3. **规范化 `SnapshotManifest`（确定性生成 `snapshot_id`）**：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    Exit,
    Autosave,
    Manual,
    PreLaunch,
    PreRestore,
    CloudImport,
    /// Phase 3 冲突解决后生成的双亲合并提交（保留两条线的血缘祖先）
    ConflictMerge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub format_version: u32,                // 固定为 1
    pub game_id: String,
    pub parent_id: Option<String>,
    pub second_parent_id: Option<String>,
    pub branch_name: String,
    pub kind: SnapshotKind,
    pub device_id: String,
    pub created_at: i64,                    // Unix 秒
    /// 按 (scope_id, rel_path) 字典序严格排序，保证同一内容确定性编码
    pub files: Vec<ManifestFileEntry>,
    /// 按 scope_id 字典序严格排序
    pub registries: Vec<ManifestRegistryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestFileEntry {
    pub scope_id: String,
    pub scope_root_template: String,        // 记录变量化模板，支持跨机重定位
    pub rel_path: String,                   // 正斜杠相对路径
    pub size: u64,
    pub mtime_unix: i64,
    pub content_hash: String,               // 原始完整文件 BLAKE3（用于校验与快速脏检）
    pub storage: ObjectStorageRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectStorageRef {
    WholeFile { object_hash: String },
    Chunked { chunk_list_hash: String, chunk_count: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestRegistryEntry {
    pub scope_id: String,
    pub root_template: String,              // 如 "<hkcu>\\Software\\Studio\\Game"
    pub tree_hash: String,                  // 指向 CAS 中的 `registry_tree` 对象
    pub key_count: u32,
    pub value_count: u32,
}
```

- `snapshot_id = blake3(canonical_postcard(SnapshotManifest)).to_hex()`。
- **内容指纹去重判等**：判定“磁盘相比 `head_snapshot` 是否有实质内容变化”时，仅比较 `(files 的 (scope_id, rel_path, content_hash), registries 的 (scope_id, tree_hash))`，忽略纯时间戳漂移。

### 4.3 注册表快照数据结构（`save-vault::registry`）

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryTree {
    pub root_subkey: String,                // 相对 HKCU 的规范化根路径
    /// 按 subkey_rel 字典序严格排序
    pub keys: Vec<RegistryKeyNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryKeyNode {
    pub subkey_rel: String,                 // "" 表示根键自身
    /// 按 value_name 字典序严格排序
    pub values: Vec<RegistryValueItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryValueItem {
    pub name: String,                       // "" 表示默认值 (Default)
    pub value_type: RegValueKind,
    pub raw_bytes: Vec<u8>,                 // Windows 原生小端字节流，100% 零损保真
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegValueKind {
    Sz,
    ExpandSz,
    Binary,
    Dword,
    DwordBigEndian,
    MultiSz,
    Qword,
}
```

### 4.4 `Vault` 核心公开接口签名

```rust
pub struct Vault { /* Arc<Mutex<Connection>> + vault_root + PathResolver */ }

impl Vault {
    pub fn open(vault_root: PathBuf, resolver: Arc<dyn PathResolver>) -> Result<Self, VaultError>;

    // --- 游戏注册（零拷贝）---
    pub fn register_game(&self, req: RegisterGameRequest) -> Result<GameRecord, VaultError>;
    pub fn list_games(&self) -> Result<Vec<GameRecord>, VaultError>;
    pub fn update_game_install_root(&self, game_id: &str, new_root: &Path) -> Result<(), VaultError>;
    pub fn set_active_rule(&self, game_id: &str, rule: SaveRuleDocument) -> Result<String, VaultError>;

    // --- 快照与脏检测 ---
    /// 扫描生效规则并提交快照；若 `skip_if_unchanged = true` 且内容与当前 head 一致则返回 Ok(None)
    pub fn commit_snapshot(&self, req: CommitSnapshotRequest) -> Result<Option<SnapshotSummary>, VaultError>;
    /// 只读比对工作区（文件 + 注册表）相对 `head_snapshot` 的增量差异，绝不写入盘
    pub fn inspect_workspace_diff(&self, game_id: &str) -> Result<WorkspaceDiff, VaultError>;
    pub fn diff_snapshots(&self, from_id: &str, to_id: &str) -> Result<SnapshotDiff, VaultError>;
    pub fn list_snapshots(&self, game_id: &str, branch: Option<&str>, limit: usize) -> Result<Vec<SnapshotSummary>, VaultError>;

    // --- 多周目分支与原子恢复 ---
    pub fn create_branch(&self, game_id: &str, new_branch: &str, from_snapshot_id: Option<&str>) -> Result<(), VaultError>;
    pub fn list_branches(&self, game_id: &str) -> Result<Vec<BranchInfo>, VaultError>;
    /// 切换分支：先落 pre_restore 快照 → 原子切换工作区与注册表 → 更新 active_branch 与 head
    pub fn switch_branch(&self, game_id: &str, target_branch: &str) -> Result<RestoreReport, VaultError>;
    /// 恢复任意历史快照（支持恢复后继续沿当前分支创建新子提交，不破坏历史 DAG）
    pub fn restore_snapshot(&self, game_id: &str, snapshot_id: &str) -> Result<RestoreReport, VaultError>;

    // --- 维护、剪枝与校验 ---
    /// 折叠旧 `autosave`（如仅保留最近 N 条或超过 24h 的退出前过程快照），事务提交后再物理 GC
    pub fn prune_and_gc(&self, policy: RetentionPolicy) -> Result<GcReport, VaultError>;
    /// 全量或抽样校验本地 CAS 对象 BLAKE3 完整性
    pub fn scrub_verify(&self, game_id: Option<&str>) -> Result<ScrubReport, VaultError>;
    /// 启动时清扫异常崩溃遗留的 `pending_operations` 与 `staging/`
    pub fn recover_incomplete_operations(&self) -> Result<Vec<String>, VaultError>;
}
```

### 4.5 原子恢复与失败回滚协议（7 步强序）

每次执行 `restore_snapshot` 或 `switch_branch` 必须严格执行以下 7 步：
1. **前置独占检查**：由上层确认目标 `game_id` 当前无运行中进程树，并获取 `game_id` 进程内排他维护锁。
2. **强制写前保护**：执行 `commit_snapshot(kind = PreRestore, skip_if_unchanged = false)`，落盘当前磁盘与注册表完整状态得到 `pre_snapshot_id`。
3. **校验并预解压到临时区**：在 `<VaultRoot>/staging/<op_id>/` 解压所有目标文件并逐一验证 `BLAKE3(extracted) == entry.content_hash`；同时反序列化验证所有目标 `RegistryTree`。**此阶段若任何块损坏，直接报错返回，原工作区零修改。**
4. **登记 `pending_operations`**：在 SQLite 中插入本次操作记录。
5. **切换磁盘文件**：对目标目录内每个待覆盖文件执行同盘符临时文件落盘 + 原子替换；对 `pre_snapshot` 存在但目标快照不存在的受保护文件执行清理（受规则 `exclude` 保护的文件绝不误删）。
6. **切换注册表**：按 `RegistryTree` 差异写入目标键值并清理脏键（保留 `exclude_values` 匹配的本机配置键）。
7. **提交元数据与清理**：单事务更新 `games.head_snapshot_id`、`games.active_branch` 并删除 `pending_operations`；清理 `staging/<op_id>/`。
   - **异常回滚**：若第 5 或第 6 步发生权限不足/文件锁死等错误，立即基于第 2 步的 `pre_snapshot_id` 反向恢复已改动的磁盘文件与注册表，确保工作区回到操作前完整状态，并向上返回明确错误。

---

## 5. Phase 1 验收 CLI 契约（`crates/cli`）

Phase 1 交付时提供无 UI 依赖的 `gamesaver-cli`，用于端到端自动化测试与实机验证：

| 命令 | 行为 |
| :--- | :--- |
| `gamesaver-cli scan <dir>` | 零拷贝扫描目录（支持 Steam 库或任意游戏文件夹），运行 L0 + L1 并输出匹配结果、置信度与规则 YAML |
| `gamesaver-cli register <exe> [--name <name>]` | 注册游戏并自动绑定高置信 L0/L1 规则 |
| `gamesaver-cli snapshot <game_id> [--note <text>]` | 执行文件 + 注册表快照，打印去重前后体积与 `snapshot_id` |
| `gamesaver-cli branch <game_id> create\|switch\|list [name]` | 创建/切换多周目分支并验证原子切换 |
| `gamesaver-cli restore <game_id> <snapshot_id>` | 回滚指定版本并打印 `pre_restore` 保护点与变更统计 |
| `gamesaver-cli verify [--gc]` | 执行 CAS 完整性校验与可选孤儿对象回收 |
