# Phase 2 子系统接口规格：`ipc-proto`、`etw-sensor`、`daemon`、L3 打分与 `session-runtime`

> **所属基线**：[next-gen-save-architecture.md](../next-gen-save-architecture.md)  
> **前置契约**：[phase1-rule-and-vault-spec.md](./phase1-rule-and-vault-spec.md)  
> **覆盖 Crate**：`crates/ipc-proto`、`crates/etw-sensor`、`crates/daemon`、`crates/rule-engine::scoring`、`crates/session-runtime`  
> **目标**：锁定权限分离 IPC 协议、三合一实时内核 ETW 内存聚合器、纯确定性 L3 行为打分数学模型，以及游戏中无锁热快照与退出提交状态机。

---

## 1. 权限分离 IPC 协议规格（`crates/ipc-proto`）

### 1.1 传输通道与安全边界
- **管道名称**：`\\.\pipe\GameSaverNext.Telemetry.v1`（双向字节流模式 `PIPE_TYPE_BYTE`，仅允许本机连接 `PIPE_REJECT_REMOTE_CLIENTS`）。
- **权限与访问控制（Defense in Depth）**：
  1. 管道 DACL：仅授予 `LocalSystem`（完全控制）与 `Interactive Users`（读写），显式拒绝 `Anonymous`、`Network`、`AppContainer` 与低完整性（Low Mandatory Level）进程。
  2. 连接后二次身份核验：Daemon 在 `Hello` 握手时通过 `GetNamedPipeClientProcessId` 读取客户端进程真实令牌的 `UserSID` 与 `SessionId`——**严禁信任客户端自报的 SID**。该连接后续仅允许接收并订阅该 `UserSID` 对应进程树及 `<hkcu>` 路径事件，杜绝多用户机器跨账号窃听。
- **二进制帧格式**：
  ```text
  +-------------------+-------------------+-------------------+------------------------+
  | payload_len (u32) | proto_ver (u16=1) | flags (u16)       | postcard(Message)      |
  | Little-Endian     | Little-Endian     | bit0: zstd_comp   | max 1 MiB              |
  +-------------------+-------------------+-------------------+------------------------+
  ```
  - 单帧超过 1 MiB 立即断开并记录告警；
  - 心跳间隔 10 秒，连续 30 秒无心跳（或管道 EOF）时 Daemon 立即撤销该客户端的活跃订阅并回归低开销空闲态。

### 1.2 双向协议消息精确定义

```rust
pub const IPC_PROTOCOL_VERSION: u16 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentToDaemon {
    /// 首帧握手；Daemon 以实测客户端进程 Token SID 为准
    Hello {
        client_version: String,
        protocol_version: u16,
    },
    /// 全量下发当前用户已纳管游戏的监控名单（增量变更时整包幂等刷新，体积 < 64 KiB）
    UpdateWatchlist {
        revision: u64,
        entries: Vec<WatchlistEntry>,
    },
    /// 通知 Daemon 某款游戏由平台主动启动，开启精确学习或守护模式
    AttachGameSession {
        game_id: String,
        root_pid: u32,
        mode: SessionCaptureMode,
    },
    /// 结束主动学习采集并要求 Daemon 冲刷最后一批内存事件后返回摘要
    FlushAndStopLearning {
        session_id: String,
    },
    Heartbeat {
        seq: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchlistEntry {
    pub game_id: String,
    /// 规范化小写 DOS 路径（不含 verbatim 前缀），支持主 exe 及同目录备选 exe
    pub executable_paths: Vec<String>,
    /// 安装目录前缀（用于 180s Launcher Handoff 同目录派生归属）
    pub install_root: String,
    /// 若该游戏尚未有激活规则，外部启动时自动以 Learning 模式采集
    pub default_mode: SessionCaptureMode,
    /// 守护态下仅将命中这些路径前缀的写事件推送给 Agent（大幅降低 IPC 流量）
    pub protected_file_prefixes: Vec<String>,
    pub protected_registry_prefixes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionCaptureMode {
    /// 已有高置信规则：仅监控受保护范围写闭（驱动热快照）+ 轻度捕获新路径（自适应发现）
    GuardAndAdapt,
    /// 未知游戏首次游玩：全量记录进程树所有非系统噪声的文件与注册表写入，供 L3 打分
    FullLearning,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonToAgent {
    Welcome {
        daemon_version: String,
        etw_providers_active: ActiveProviders,
        verified_user_sid: String,
    },
    /// 平台外（桌面/Steam）或平台内启动的游戏进程被内核捕获
    GameSessionStarted {
        session_id: String,
        game_id: String,
        root_pid: u32,
        image_path: String,
        started_at_ms: i64,
        mode: SessionCaptureMode,
    },
    /// 进程树扩张（Launcher 转交或派生子进程）
    ProcessTreeUpdated {
        session_id: String,
        added_pids: Vec<ProcessNodeInfo>,
    },
    /// 200ms 批量聚合的文件事务事件
    FileActivityBatch {
        session_id: String,
        events: Vec<NormalizedFileEvent>,
    },
    /// 200ms 批量聚合的注册表写入事件
    RegistryActivityBatch {
        session_id: String,
        events: Vec<NormalizedRegistryEvent>,
    },
    /// 整棵进程树（含 180s Launcher Handoff 窗口结束）已彻底退净
    GameSessionExited {
        session_id: String,
        game_id: String,
        ended_at_ms: i64,
        total_file_events: u64,
        total_registry_events: u64,
        had_telemetry_gap: bool,
    },
    /// 环形缓冲区发生背压丢包，Agent 需在退出时对受保护目录补做一次全量扫描兜底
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
```

---

## 2. 纯内存三合一实时 ETW 引擎规格（`crates/etw-sensor` & `crates/daemon`）

### 2.1 订阅的三大 Windows 内核 Provider

Daemon 仅维护**一个**进程内实时 ETW 会话（命名 `GameSaverNext-LiveKernel-v1`，启动前若检测到同名残留会话先 `ControlTraceW(EVENT_TRACE_CONTROL_STOP)` 清理），使用 `EVENT_TRACE_REAL_TIME_MODE`（零 `.etl` 落盘）：

| Provider 名称 | GUID | 启用 Keywords | 订阅事件 | 平时开销控制 |
| :--- | :--- | :--- | :--- | :--- |
| `Microsoft-Windows-Kernel-Process` | `{22FB2CD6-0E7B-422B-A0C7-2FAD1FD0E716}` | `0x10` (`WINEVENT_KEYWORD_PROCESS`) | `ProcessStart (1)`, `ProcessStop (2)` | 始终常开；系统级进程启停极低频，空闲 CPU < 0.1% |
| `Microsoft-Windows-Kernel-File` | `{EDD08927-9CC4-4E65-B970-C2560FB5C289}` | `0x1EB0` (`CREATE \| CLEANUP \| CLOSE \| READ \| WRITE \| SET_INFO \| RENAME \| DELETE`) | `NameCreate`, `Create`, `Read`, `Write`, `SetDelete`, `RenamePath`, `Cleanup`, `Close` | **按需激活或消费回调首行 `tracked_pids.contains(&pid)` 纳秒级丢弃**；无活跃游戏会话时直接 `EnableTraceEx2(..., DISABLE)` 零开销！ |
| `Microsoft-Windows-Kernel-Registry` | `{70EB4F03-C1DE-4F73-A051-33D13D5413BD}` | `0x0F00` (`CreateKey \| SetValueKey \| DeleteValueKey \| DeleteKey`) | `CreateKey`, `SetValueKey`, `DeleteValueKey`, `DeleteKey` | 同上：**仅当存在至少 1 个活跃游戏会话时动态开启**，全部游戏退出后立即关闭！ |

> **关键性能优化**：空闲态下只有 `Kernel-Process` 处于开启状态（几乎零事件）；一旦 `Kernel-Process` 匹配到 Watchlist 中的某款游戏启动，Daemon 在 5 ms 内动态 `EnableTraceEx2` 打开 `Kernel-File` 与 `Kernel-Registry`，整机所有活跃游戏退净后再关闭——彻底消除桌面空闲时的内核事件开销！

### 2.2 `EtwEventSource` 可测抽象（支撑毫秒级离线确定性回放测试）

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RawKernelEvent {
    ProcessStart { ts_ms: i64, pid: u32, ppid: u32, session_id: u32, image_nt_path: String },
    ProcessStop  { ts_ms: i64, pid: u32, exit_code: i32 },
    FileCreate   { ts_ms: i64, pid: u32, file_obj: u64, nt_path: String, create_disposition: u32 },
    FileRead     { ts_ms: i64, pid: u32, file_obj: u64, bytes: u32 },
    FileWrite    { ts_ms: i64, pid: u32, file_obj: u64, bytes: u32 },
    FileRename   { ts_ms: i64, pid: u32, file_obj: u64, new_nt_path: String },
    FileDelete   { ts_ms: i64, pid: u32, file_obj: u64 },
    FileClose    { ts_ms: i64, pid: u32, file_obj: u64 },
    RegSetValue  { ts_ms: i64, pid: u32, key_nt_path: String, value_name: String, value_type: u32, data_len: u32 },
    RegDeleteVal { ts_ms: i64, pid: u32, key_nt_path: String, value_name: String },
}

pub trait EtwEventSource: Send {
    fn start(&mut self, sink: crossbeam_channel::Sender<RawKernelEvent>) -> Result<(), SensorError>;
    fn set_io_providers_enabled(&mut self, enabled: bool) -> Result<(), SensorError>;
    fn stop(&mut self) -> Result<(), SensorError>;
}
```
- 生产环境：`WindowsLiveEtwSource`（基于 `ferrisetw` + `windows` API）。
- CI 与单元测试：`ReplayEventSource`（从 JSONL / Postcard fixture 毫秒级回放真实录制的内核事件流）。

### 2.3 内存聚合状态机设计

1. **进程树与 180 秒 Launcher Handoff 状态机**：
   - 当 `ProcessStart(pid, ppid, image_path)` 到达：
     - 情况 A：`ppid` 已属于某个活跃 `session_id` → 将 `pid` 加入该进程树（过滤已知不相关系统助手如 `WerFault.exe` / `conhost.exe` 仅不计入阻断退出）。
     - 情况 B：`image_path` 匹配 Watchlist 某款游戏的 `executable_paths` → 若该游戏没有活跃会话则新建会话；若处于 `HandoffGrace` 则续接原会话。
     - 情况 C：某游戏正处于 `HandoffGrace`（原启动器进程已退出，距退出 ≤ 180 秒），且新启动进程的 `image_path` 位于该游戏的 `install_root` 子目录内 → 自动归并进该会话（完美覆盖 Steam 启动器/防破解壳/二次引导器转交）。
   - 当某会话所有 `tracked_pids` 全部退出：
     - 若总运行时长 < 15 秒（典型启动器转交特征）→ 进入 `HandoffGrace`（观察 10 秒，若有新进程在 `install_root` 内拉起则续接，超时则发 `GameSessionExited`）；
     - 若总运行时长 ≥ 15 秒 → 宽限 2 秒冲刷延迟到达的 `FileClose` 事件后立即发 `GameSessionExited`。
2. **NT 设备路径翻译缓存**：
   - 启动时与每次卷变更时建立 `\Device\HarddiskVolumeN\` → `C:\` 映射表，在内存 O(1) 将内核 NT 路径转为标准 DOS 路径。
3. **文件事务归并器（`FileTransactionCoalescer`）**：
   - 维护 `file_obj -> OpenFileState { dos_path, read_bytes, write_bytes, first_write_ms, last_write_ms, deleted, renamed_to }`。
   - 在 200ms 滑动窗口内将原始操作合并为高层语义事件：
     ```rust
     #[derive(Debug, Clone, Serialize, Deserialize)]
     pub struct NormalizedFileEvent {
         pub ts_ms: i64,
         pub pid: u32,
         pub dos_path: String,
         pub op: FileSemanticOp,
         pub write_bytes: u64,
         pub was_read_before_write: bool,
     }

     #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
     pub enum FileSemanticOp {
         CreateAndWrite,
         ModifyInPlace,
         AtomicReplace,   // 观测到 temp 文件写入后 Rename 覆盖目标文件（含 .bak 轮转）
         Delete,
     }
     ```
4. **注册表前置归一化与噪声过滤**：
   - 仅保留目标用户的 `\REGISTRY\USER\<UserSID>\Software\...`，实时改写为 `<hkcu>\Software\...`；
   - 在 Daemon 侧即直接丢弃系统高频噪声前缀（`Software\Microsoft\Windows\CurrentVersion\Explorer`、`Software\Microsoft\DirectInput`、`Software\Microsoft\Multimedia`、`Software\Classes`、`Software\Policies`），不浪费管道带宽。

---

## 3. L3 纯确定性多维行为打分引擎规格（`rule-engine::scoring`）

### 3.1 输入与输出结构

```rust
#[derive(Debug, Clone)]
pub struct LearningTraceSession {
    pub game_id: String,
    pub install_root: PathBuf,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    /// L0/L1 透传的高先验候选路径模板（若命中可获得先验加分）
    pub prior_hint_roots: Vec<String>,
    pub file_events: Vec<NormalizedFileEvent>,
    pub registry_events: Vec<NormalizedRegistryEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredRuleProposal {
    pub suggested_rule: SaveRuleDocument,
    pub overall_confidence: u8,
    pub file_evaluations: Vec<EvaluatedPath>,
    pub registry_evaluations: Vec<EvaluatedRegistryKey>,
    pub filtered_noise_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluatedPath {
    pub dos_path: String,
    pub template_path: String,
    pub score: i32,                          // -100..=100
    pub verdict: CandidateVerdict,           // ConfirmedSave (>=50) | Suspected (25..50) | ConfigOnly | Noise (<25)
    pub factors: Vec<ScoreFactor>,           // 透明中文可解释因子
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreFactor {
    pub code: &'static str,                  // 如 "atomic_replace", "boot_only_penalty", "noise_dir_veto"
    pub delta: i32,
    pub reason: String,
}
```

### 3.2 时间轴分割与保存脉冲（Burst Window）算法

设会话总时长 $T = t_{\text{end}} - t_0$：
1. **启动基线截止点**：
   $$t_{\text{warm}} = t_0 + \min(45{,}000\text{ ms},\ \lfloor 0.35 \cdot T \rfloor)$$
   （若 $T < 20{,}000\text{ ms}$，视为短测试会话，不做启动期降权：$t_{\text{warm}} = t_0$）。
2. **写事件聚簇（Save Burst Clustering）**：
   - 将所有落盘写入事件按时间戳排序，相邻写入间隔 $\le 3{,}000\text{ ms}$ 归为同一脉冲簇 $B_k$。
   - **纯启动噪声判别**：若某文件全部写入都发生在 $[t_0, t_{\text{warm}}]$ 且在稳定游玩期 $(t_{\text{warm}}, t_{\text{end}}]$ 再无任何更新 → 触发 `boot_only_penalty`（-25）；若在启动期连续高频追加写入超过 20 次（典型启动日志）→ 触发 `high_freq_log_penalty`（-40）。
   - **稳定期脉冲加分**：若文件在 $(t_{\text{warm}}, t_{\text{end}}]$ 内被写入，且写入完成后立刻关闭句柄无持续流式追加 → `active_phase_burst`（+20）；若存在 $\ge 2$ 个间隔超过 15 秒的独立脉冲写入同一路径 → `multi_save_update`（+25）。

### 3.3 五维权重表与硬否决规则

| 规则类别 | 因子 Code | 权重 | 触发条件 |
| :--- | :--- | :---: | :--- |
| **硬否决** | `zero_byte_veto` | Veto | 最终落盘文件为 0 字节（空占位/锁文件） |
| **硬否决** | `noise_dir_veto` | Veto | 路径任一段命中系统/引擎噪声黑名单（`ShaderCache`, `GPUCache`, `Code Cache`, `DawnCache`, `Crashpad`, `Logs`, `Temp`, `Cache`, `Analytics`, `DXCache`, `D3DSCache`, `telemetry`） |
| **硬否决** | `noise_ext_veto` | Veto | `.log`, `.dmp`, `.mdmp`, `.tmp`, `.lock`, `.lck`, `.pid`, `.pak`, `.dll`, `.exe`, `.mp4`, `.bik`；或 `.txt` 文件名命中 `log/debug/error/crash/trace/output` |
| **硬否决** | `binary_header_veto` | Veto | 512B 魔数探针命中 PE (`MZ`), DXBC, SPIR-V, SQLite 浏览器缓存特征, 视频流头；或单文件 > 200 MiB 且非已知模拟器记忆卡 |
| **IO 行为** | `atomic_replace` | +35 | `FileSemanticOp::AtomicReplace` |
| **IO 行为** | `read_modify_write` | +25 | `was_read_before_write == true` 且非纯日志追加 |
| **IO 行为** | `multi_save_update` | +25 | 稳定期跨 ≥ 15s 多次更新 |
| **IO 行为** | `active_phase_burst` | +20 | 稳定游玩期写入并迅速关闭 |
| **IO 行为** | `exit_flush_write` | +15 | 进程退出前 10 秒内写入（退出自动保存） |
| **路径先验** | `l1_prior_hint` | +30 | 落入 L0/L1 提供的 `prior_hint_roots` |
| **路径先验** | `save_dir_hint` | +20 | 父目录名命中 `save / saves / savedata / savegames / profile / slot` |
| **命名/后缀** | `strong_save_ext` | +15 | `.sav / .save / .rpgsave / .rmmzsave / .es3 / .sl2 / .ksd / .sol / .gsv` |
| **命名/后缀** | `slot_pattern_name` | +15 | 文件名匹配 `^(auto|quick|slot|save|profile|system|global|data)[_\-]?\d*` |
| **内容探针** | `structured_payload` | +10 | 512B 只读探针识别为 JSON / XML / UTF-8 INI / Zlib / Zstd / Gzip / 合理大小二进制（16 B – 64 MiB） |
| **负向惩罚** | `boot_only_penalty` | -25 | 仅启动基线期写入，稳定期零更新 |
| **负向惩罚** | `config_only_hint` | -15 | 仅命中 `settings.ini / config.json / graphics.cfg / options.xml` 且无进度文件伴随 |

### 3.4 共享容器防扩张护栏算法（`SharedRootGuard`）

将所有 `ConfirmedSave`（`score >= 50`）文件聚合为 `FileScopeRule` 时，强制执行：
1. 定义受保护的**不可直绑共享根集合** `SHARED_ROOTS`：
   - `<gameRoot>`、`<winAppData>`、`<winLocalAppData>`、`<winLocalAppDataLow>`、`<winDocuments>`、`<winDocuments>/My Games`、`<winPublicDocuments>`、`<winSavedGames>`、`<winProgramData>`、`<steamUserData>`、`<steamUserData>/<steamId>`、`<winAppData>/GSE Saves`、`<winAppData>/Goldberg SteamEmu Saves`。
2. 对每个候选文件的父目录做归一化：
   - 若父目录位于某 `SHARED_ROOT` 下**至少 1 层专属游戏子目录**（或当父目录本身是 `<gameRoot>/save` 这类强存档容器目录）→ 可归并为 `WholeSubtree`（自动注入默认 `exclude` 清单）或 `IncludeGlobs`。
   - 若文件直接散落在 `SHARED_ROOT` 顶层（例如直接写在 `<gameRoot>/save01.sav` 或 `<winDocuments>/game.sav`）→ **强制降级为 `FileScopePolicy::ExplicitFiles`**！仅列出观测到的精确文件名，并最多把同目录下严格同后缀的槽位兄弟文件（如 `save02.sav`）列为待确认建议，绝不扩展为整个目录递归保护。

---

## 4. 会话编排与游戏中热快照规格（`crates/session-runtime`）

### 4.1 统一会话状态机（平台内启动 & 平台外启动无差别收敛）

```rust
#[async_trait]
pub trait SessionOrchestrator: Send + Sync {
    /// 平台内启动游戏：预检云端分叉 → 脏档保护(pre_launch) → 普通权限 CreateProcess → 通知 Daemon 挂载
    async fn launch_game(&self, game_id: &str, opts: LaunchOptions) -> Result<LaunchOutcome, SessionError>;

    /// 处理来自 Daemon 的事件流（统一接管平台内与桌面/Steam 外部启动的游戏）
    async fn handle_daemon_event(&self, event: DaemonToAgent) -> Result<(), SessionError>;

    /// 查询当前全部活跃游戏会话（驱动 UI “运行中 / 热备状态” 实时展示）
    fn list_active_sessions(&self) -> Vec<ActiveSessionView>;
}

#[derive(Debug, Clone)]
pub enum LaunchOutcome {
    Started { session_id: String, pid: u32, pre_launch_snapshot: Option<String> },
    BlockedByCloudConflict { game_id: String, conflict_branches: Vec<String> },
}
```

### 4.2 游戏中无锁静默热快照（`autosave`）协议

当处于 `GuardAndAdapt` 状态的活跃会话收到 `FileActivityBatch` 且至少一条文件命中当前游戏的生效 `SaveRuleDocument`：
1. **防抖计时器**：为该 `game_id` 设置/重置 **5 秒防抖计时器**（同时设 60 秒最大防抖上界，避免游戏高频每 3 秒写一次导致一直饿死不快照）。
2. **最小冷却间隔**：同一游戏两次 `autosave` 热快照间隔不得小于 **60 秒**（可配置），防止 I/O 抖动。
3. **无锁只读探针（绝不强制中断或使用 VSS）**：
   - 扫描该规则下的受保护文件，尝试以 Win32 `CreateFileW(GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, OPEN_EXISTING)` 打开。
   - 若任一文件返回 `ERROR_SHARING_VIOLATION`（说明游戏正独占锁死写入）→ **静默跳过本次热快照**，等待下次写闭事件再试，绝不向用户弹报错扰民。
4. **二次一致性校验（Anti-Tearing Guard）**：
   - 复制/哈希所有受保护文件前后分别检查 `(file_size, mtime)`；若快照期间发现任一文件正在被游戏改写（前后元数据不一致）→ 丢弃本次半成品草稿，10 秒后重试一次。
5. **轻量落库与退出折叠**：
   - 提交 `SnapshotKind::Autosave`，**不触发云端上传**（避免游戏运行期间占带宽）；
   - 游戏退出成功提交正式 `SnapshotKind::Exit` 后，保留最近 `keep_autosaves_per_session`（默认 2 条）或按 24 小时策略自动折叠清理过程快照并回收孤儿对象。

### 4.3 退出后句柄释放检测与重试协议

收到 `DaemonToAgent::GameSessionExited` 后：
1. 若 `had_telemetry_gap == true` 或模式为 `GuardAndAdapt`，执行受保护规则全量扫描提交 `SnapshotKind::Exit`。
2. 若读文件遇到 `ERROR_SHARING_VIOLATION`（如 Steam Cloud 同步进程或游戏残余卸载线程短暂持锁）：
   - 调用 Windows **Restart Manager**（`RmStartSession` + `RmRegisterResources` + `RmGetList`）记录当前持锁进程名供日志诊断；
   - 按指数退避重试（`250ms → 500ms → 1s → 2s → 4s`，累计最多 15 秒）；
   - 重试成功后提交 `exit` 快照并触发 Phase 3 后台增量云同步；若 15 秒后仍被外部进程锁死，标记该游戏存在待提交脏档并在 UI 提示一键重试，绝不丢弃状态。
3. 若本次会话为 `FullLearning` 模式：
   - 将收集到的 `LearningTraceSession` 交由 L3 `scoring` 计算 `ScoredRuleProposal`；
   - 若 `overall_confidence >= 85` 且全部范围均安全（无共享根告警）→ 自动入队 `rule_suggestions`（或按用户偏好直接生效并弹出轻量通知卡片）；否则保持 `pending_review` 等待用户一键确认。
