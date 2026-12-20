# Phase 3 子系统接口规格：`sync-engine`（多后端、Packfile、E2E 加密与 DAG 冲突）

> **所属基线**：[next-gen-save-architecture.md](../next-gen-save-architecture.md)  
> **前置契约**：[phase1-rule-and-vault-spec.md](./phase1-rule-and-vault-spec.md)、[phase2-daemon-etw-scoring-spec.md](./phase2-daemon-etw-scoring-spec.md)  
> **覆盖 Crate**：`crates/sync-engine`（及预留给 `crates/body-archive-ext` 的解耦协作接口）  
> **目标**：锁定统一远端存储原语、客户端端到端加密信封、Packfile 二进制格式、无锁多机并发 ref 协议，以及 Git 式 Commit DAG 同步与冲突解决 API。

---

## 1. 统一远端存储抽象（`sync-engine::storage`）

### 1.1 `RemoteStorage` Trait 与能力声明

为了用同一套同步协议同时驱动 **OpenDAL 标准后端** 与 **百度网盘等私有网盘适配器**，远端存储抽象严格收敛为 6 个最小原语加一份能力声明：

```rust
#[derive(Debug, Clone, Copy)]
pub struct RemoteCapabilities {
    /// 是否原生支持 HTTP Range 局部读取（S3/R2/WebDAV/SMB = true；部分网盘 = false）
    pub supports_range_read: bool,
    /// 单次 Packfile 目标上限字节数（默认 16 MiB；可按网盘限速策略调整）
    pub target_pack_bytes: usize,
    /// 推荐并发上传/下载数（S3 = 4~8，WebDAV = 2~4，百度网盘 = 1~2）
    pub max_concurrency: usize,
    /// 是否需要额外的请求频率平滑（令牌桶退避）
    pub rate_limited: bool,
}

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub path: String,             // 相对仓库根的正斜杠路径，无前导斜杠
    pub size: u64,
    pub etag: Option<String>,
    pub mtime_unix: Option<i64>,
    pub is_dir: bool,
}

#[async_trait]
pub trait RemoteStorage: Send + Sync {
    fn driver_name(&self) -> &'static str;
    fn capabilities(&self) -> RemoteCapabilities;

    async fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, SyncError>;
    async fn head(&self, path: &str) -> Result<Option<RemoteEntry>, SyncError>;
    async fn read(&self, path: &str) -> Result<Bytes, SyncError>;
    /// 若 `supports_range_read == false`，默认返回 `SyncError::UnsupportedOperation`，由上层走整 Pack 拉取缓存
    async fn read_range(&self, path: &str, offset: u64, len: u64) -> Result<Bytes, SyncError>;
    /// 语义要求：覆盖写（幂等）；实现层需保证写盘或远端替换的原子性/完整性校验
    async fn write(&self, path: &str, data: Bytes) -> Result<(), SyncError>;
    async fn delete(&self, path: &str) -> Result<(), SyncError>;
}
```

### 1.2 驱动实现矩阵

| 驱动标识 | 实现方式 | 关键细节 |
| :--- | :--- | :--- |
| `s3` | `opendal::services::S3` | 覆盖 AWS S3、Cloudflare R2、Aliyun OSS、Backblaze B2、MinIO；支持 `read_range` |
| `webdav` | `opendal::services::Webdav` | 覆盖坚果云、Alist、群晖 NAS、Nextcloud；自动按需 `MKCOL` 建父目录 |
| `onedrive` | `opendal::services::Onedrive` | OAuth2 刷新令牌托管于 Windows DPAPI |
| `smb` / `local` | `opendal::services::Fs` | 本地移动硬盘、局域网 SMB 共享、Syncthing 文件夹；零网络依赖 |
| `baidu` | 专用 `BaiduNetdiskStorage` 适配器 | 实现同一 `RemoteStorage` Trait：复用成熟 OAuth2 刷新、4 MiB 分片 precreate/superfile2 上传、对 `31034 / 429` 限流做指数退避令牌桶；`supports_range_read = false`（按整个 Packfile 拉取后解压命中所有所需对象） |

---

## 2. 客户端端到端加密协议（`sync-engine::crypto`）

### 2.1 密钥层级与本机托管
- **零知识原则**：开启 E2E 加密后，云端只看到 `repo.json` 密钥信封与无可读扩展名的密文块；口令与明文主密钥永不上传。
- **密钥派生与包装流程**：
  1. 初始化远端仓库时，本地密码学随机生成 256-bit `MasterKey`（`OsRng`）。
  2. 用户同步口令经 **Argon2id**（参数：`m_cost = 65536 KiB`, `t_cost = 3`, `p_cost = 4`, 16 字节随机 `salt`）派生出 256-bit `KEK`。
  3. 用 `KEK` + `ChaCha20-Poly1305` 封装 `MasterKey`，连同 Argon2id 参数一起写入远端 `repo.json`（明文仅含算法参数与密文信封）。
  4. 本机解锁后，将 `MasterKey` 使用 Windows **DPAPI (`CryptProtectData`, `CRYPTPROTECT_UI_FORBIDDEN`)** 密封存入本地 `sync_remotes.config_encrypted`，日常后台同步无需重复输入口令。
  5. **恢复密钥（Recovery Key）**：首次建仓强制生成一组 32 字节 Base32 分组恢复码供用户离线备份，支持不靠原口令重置 `KEK`。

### 2.2 统一二进制加密信封格式（`GSEC`）

所有加密对象（Packfile `.gsp`、PackIndex `.idx`、SnapshotManifest `.gsm`、设备引用 `.ref`）均包裹在同一信封中：

```text
+-------------------+-------------------+-------------------+-------------------+------------------------+------------------+
| Magic ("GSEC",4B) | Ver (u16 = 1)     | CipherId (u16=1)  | Nonce (12 bytes)  | Ciphertext (N bytes)   | Poly1305 Tag(16B)|
+-------------------+-------------------+-------------------+-------------------+------------------------+------------------+
```

- `CipherId = 1` 表示 `ChaCha20-Poly1305`（IETF 96-bit Nonce）；
- **强制 AAD（Associated Authenticated Data）防替换/跨路径重放**：
  ```text
  AAD = "gamesaver-v2" || 0x00 || remote_rel_path || 0x00 || format_version_be_u16
  ```
  即使恶意云端或损坏的网盘把文件 A 的密文挪到路径 B，解密时 Poly1305 校验必然立即失败。
- 当用户关闭 E2E 加密（`e2e_enabled = false`，例如纯本地 NAS/局域网 SMB 场景）时，走明文直通编码器（`PlainCodec`），上层同步逻辑完全无感。

```rust
pub trait PayloadCodec: Send + Sync {
    fn encode(&self, remote_path: &str, plaintext: &[u8]) -> Result<Bytes, SyncError>;
    fn decode(&self, remote_path: &str, wire: &[u8]) -> Result<Bytes, SyncError>;
}
```

---

## 3. Packfile 二进制协议与无锁远端布局（`sync-engine::pack`）

### 3.1 远端目录拓扑（按设备隔离的无锁并发设计）

```text
<RemoteRoot>/gamesaver-v2/
├── repo.json                                        # 仓库标识、协议版本、加密信封
├── catalog/
│   └── device__<device_id>.json(.enc)               # 各设备维护的游戏元数据与规则摘要（按设备隔离写，无写冲突）
└── games/
    └── <game_id>/
        ├── packs/
        │   ├── <pack_hash>.gsp                      # 合并多个 CAS 对象的 Packfile（<= 16 MiB）
        │   └── <pack_hash>.idx                      # 该 Pack 的轻量索引（object_hash -> offset/len）
        ├── manifests/
        │   └── <snapshot_id>.gsm                    # 单个 Commit 快照清单（已含 parent_id 血缘与文件/注册表树）
        └── refs/
            └── <branch_slug>__<device_id>.ref       # 设备专属分支指针文件（绝对无多机写覆盖冲突！）
```

**为什么 `refs/` 必须按 `<branch_slug>__<device_id>.ref` 隔离**：
- 百度网盘、OneDrive 和大量 WebDAV 服务不支持严格的 `If-Match / PutIfAbsent` 原子条件写。如果设备 A 和设备 B 同时写同一个 `refs/main.ref`，后写入者会静默覆盖前者，导致分叉丢失。
- 改为**每台设备只写自己的 `<branch>__<device_id>.ref`** 后，两台设备并发离线推送完全无锁冲突；任意设备同步时列出 `refs/` 下同分支的所有 `*.ref`，立即通过本地/远端 Manifest 重建出完整的双亲/分叉 DAG！

### 3.2 Packfile (`.gsp`) 与索引 (`.idx`) 二进制布局

**Packfile (`.gsp`) 明文内部结构**（整体外层再套 `PayloadCodec` 加密或直通）：
```text
+-----------------------------------------------------------------------+
| Header (16 bytes):                                                    |
|   Magic "GSPK" (4B) | FormatVer (u16=1) | Flags (u16=0) | Count (u32) | Reserved (4B) |
+-----------------------------------------------------------------------+
| Entry 0:                                                              |
|   ObjectHash (32B BLAKE3 raw) | ObjectKind (u8) | StoredLen (u32 LE)  |
|   PayloadBytes (already Zstd-compressed from local CAS, StoredLen B)  |
+-----------------------------------------------------------------------+
| Entry 1 ... Entry N-1                                                 |
+-----------------------------------------------------------------------+
| PackTrailer (32 bytes): BLAKE3(Header || Entry 0 .. Entry N-1)        |
+-----------------------------------------------------------------------+
```

- **零重复压缩**：Packfile 直接搬运本地 CAS 中已经过 Zstd 压缩的块字节，CPU 零额外开销；
- **分包上限**：单次推送的所有缺块按 `capabilities().target_pack_bytes`（默认 16 MiB）切分为 1 至多个 Packfile；若单个不可再分块（≤ 4 MiB）或少量大块合包超出阈值则自然另起新包；
- **独立 `.idx` 索引文件**：记录 `Vec<(ObjectHash[32], offset: u64, len: u32)>`，使支持 `read_range` 的后端（S3/WebDAV）在只需下载 1 个对象时，先读几 KB 的 `.idx`，再精准 `read_range` 拉取目标字节区间（不支持 `read_range` 的百度网盘则拉取整包并把包内所有对象一并缓存进本地 CAS）。

---

## 4. Commit DAG 同步状态机与冲突 API（`sync-engine::dag`）

### 4.1 远端 Ref 结构与拓扑关系判定

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBranchRef {
    pub format_version: u32,             // 1
    pub game_id: String,
    pub branch_name: String,
    pub device_id: String,
    pub device_name: String,
    pub tip_snapshot_id: String,
    /// 最近 8 个祖先快照 ID（加速首轮快速血缘判定，减少拉取中间 manifest 次数）
    pub recent_ancestors: Vec<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DagRelation {
    UpToDate,
    /// 本机 tip 是所有其他设备 ref tip 的后代 → 可直接增量推送
    Ahead { missing_remote_snapshots: Vec<String> },
    /// 存在唯一领先远端 tip 且它是本机 tip 的后代 → 可安全快进拉取
    Behind { target_tip: String, from_device: String },
    /// 存在至少一个远端设备 tip 与本机 tip 互不为祖先 → 真分叉冲突！
    Diverged {
        local_tip: String,
        remote_tips: Vec<RemoteBranchRef>,
        common_ancestor: Option<String>,
    },
}
```

**严格拓扑判定算法（免疫设备时钟漂移）**：
1. 列出 `games/<game_id>/refs/` 下属于当前 `branch_name` 的全部 `*.ref` 文件。
2. 对任何未知的 `tip_snapshot_id`，顺着 `manifest.parent_id`（及 `second_parent_id`）按需拉取远端 `manifests/<id>.gsm`（仅几 KB）写入本地只读 DAG 索引，直到命中本地已知快照或到达创世快照（`parent_id == None`）。
3. 将所有设备的最新 tip（含本机 `local_tip`）构成集合 $T$，剔除其中任何是集合内其他节点严格祖先的旧指针，得到**活跃前沿集合（Frontier）** $F \subseteq T$：
   - $|F| = 1$ 且唯一元素为 `local_tip`：
     - 若所有远端 ref 都等于 `local_tip` → `UpToDate`；
     - 否则 → `Ahead`。
   - $|F| = 1$ 且唯一元素为某远端 `remote_tip`（`local_tip` 是其严格祖先）→ `Behind`。
   - $|F| \ge 2$ → **`Diverged`（真分叉）**！

### 4.2 同步执行与分叉保留协议

```rust
#[async_trait]
pub trait SyncEngine: Send + Sync {
    /// 只读探查当前游戏某分支与远端的拓扑关系（不修改本地工作区或远端）
    async fn inspect_sync_status(
        &self,
        remote_id: &str,
        game_id: &str,
        branch: &str,
    ) -> Result<SyncStatusReport, SyncError>;

    /// 执行后台自动同步（退出后 / 定时调用）：
    /// - Ahead: 打包上传缺块 Packfile → 上传 Manifest → 最后更新本机 .ref（严格提交序，中途断网可幂等续传）
    /// - Behind: 若本地工作区干净且开启自动快进，则拉取缺块并原子更新工作区；若本地有脏档，仅拉入本地仓库不覆写磁盘
    /// - Diverged: 绝不覆写！拉取对方缺失快照并在本地创建 `conflict/<device>-<YYYYMMDD-HHMM>` 分支，通知 UI
    async fn sync_game_auto(
        &self,
        remote_id: &str,
        game_id: &str,
        branch: &str,
    ) -> Result<SyncExecutionReport, SyncError>;

    /// 获取冲突分支双边对比视图（供启动前弹窗 / 详情页渲染）
    fn build_conflict_comparison(
        &self,
        game_id: &str,
        local_branch: &str,
        conflict_branch: &str,
    ) -> Result<ConflictComparisonView, SyncError>;

    /// 用户明确抉择解决分叉（非破坏性：另一条线仍永久保留为归档/历史分支）
    async fn resolve_conflict(
        &self,
        remote_id: &str,
        game_id: &str,
        req: ResolveConflictRequest,
    ) -> Result<RestoreReport, SyncError>;

    /// 新机器冷启动：读取远端 `catalog/` 与所有游戏规则，自动匹配本机已安装游戏并按 `<steamId>` 重映射恢复
    async fn bootstrap_new_machine(
        &self,
        remote_id: &str,
        opts: BootstrapOptions,
    ) -> Result<BootstrapReport, SyncError>;
}

#[derive(Debug, Clone)]
pub enum ConflictResolutionChoice {
    /// 沿本地进度继续：在 `local_branch` 创建一个双亲合并提交（`parent = local_tip`, `second_parent = remote_tip`），
    /// 内容取本地，标记冲突分支已归档（历史永存），随后推送消除分叉
    KeepLocalAndSupersede,
    /// 采纳远端进度：先落 `pre_restore` → 原子切换工作区为 `remote_tip` → 创建双亲合并提交（内容取远端）并推送
    AdoptRemoteAndSupersede,
    /// 两条线分开玩：把远端分支重命名为用户自定义周目名（如 `laptop-run`），两条分支独立继续演进
    SplitIntoIndependentBranch { new_branch_name: String },
}
```

**上传严格提交序（防断网产生云端孤立指针）**：
1. 对比远端已有 `.idx` 索引集合，计算出本次 `Ahead` 提交链上云端缺失的所有 `object_hash`（去重后仅传增量缺块）。
2. 先上传所有新建 `.gsp` Packfile 与对应 `.idx` 索引文件。
3. 再按拓扑序（父在前、子在后）上传所有缺失的 `.gsm` Manifest。
4. **最后一步**更新本机专属 `refs/<branch_slug>__<device_id>.ref`。
   - 任何步骤断网中断，远端 ref 仍指向上一个完整状态，下次同步自动跳过已上传的 Packfile/Manifest 实现天然断点续传。

### 4.3 跨机 / 跨账号 `<steamId>` 重映射流程

当设备 B 拉取设备 A 上传的 `SnapshotManifest` 并准备写入工作区时：
1. 读取每个 `ManifestFileEntry.scope_root_template`（如 `<winAppData>/EldenChronicle/<steamId>`）与对应 `SaveRuleDocument.steam_id_format`。
2. 调用本机 `PathResolver::resolve_file_template`：
   - 若规则指定了本游戏覆盖 ID → 使用覆盖 ID；
   - 否则按 `steam_id_format` 取本机 `primary_steam3_id` / `primary_steam64_id`；
   - 若目标目录下已存在唯一数字子目录（例如 Goldberg 固定 ID `76561197960287930`）且与本机正版 ID 不同 → 在 UI 提示一次“检测到本机模拟层/另一账号目录，是否映射到 `<detected_id>`”并记忆为本机该游戏的 `steam_id_override`。
3. 写入磁盘后，后续本机提交新快照仍以 `<steamId>` 模板存盘，实现正版机 ↔ 学习版机 ↔ 多账号机的透明双向互传。

---

## 5. 可选解耦模块协作契约（`crates/body-archive-ext` 预留接口）

为保证游戏本体归档扩展与存档核心彻底解耦（不反向污染 `save-vault` / `session-runtime`），只暴露两个极简单向协作 Trait：

```rust
/// 由 `rule-engine` + `save-vault` 提供给 `body-archive-ext` 的只读排除清单接口
pub trait BodyExclusionProvider: Send + Sync {
    /// 返回 `<gameRoot>` 下所有属于当前受保护存档的相对路径/glob，本体打包时必须剔除
    fn protected_relative_exclusions(&self, game_id: &str) -> Result<Vec<String>, RuleEngineError>;
}

/// `body-archive-ext` 直接复用 `sync-engine` 已配置的 `Arc<dyn RemoteStorage>` 与 `Arc<dyn PayloadCodec>`，
/// 远端存储隔离在 `<RemoteRoot>/gamesaver-v2/bodies/<game_id>/` 下，与 `games/<game_id>/` 存档目录完全隔离。
```
