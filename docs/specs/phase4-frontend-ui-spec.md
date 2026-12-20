# Phase 4 子系统接口规格：桌面前端架构、交互原型与前后端契约（`ui` & `app-tauri`）

> **所属基线**：[next-gen-save-architecture.md](../next-gen-save-architecture.md)（ADR-008）  
> **前置契约**：[Phase 1](./phase1-rule-and-vault-spec.md)、[Phase 2](./phase2-daemon-etw-scoring-spec.md)、[Phase 3](./phase3-sync-packfile-crypto-spec.md)  
> **覆盖模块**：`ui/`（Vue 3 + TypeScript + Pinia + Tailwind CSS v4 + Reka UI）、`crates/app-tauri`（普通权限桌面宿主 + 托盘常驻代理桥接）  
> **目标**：彻底脱离旧版单页巨型组件与 4 步复制向导包袱，围绕 v2 的**零拷贝秒接入、实时内核守护、多周目分支时间线、Git 双分支冲突抉择与多云加密同步**建立现代化桌面端架构与精确 IPC 契约。

---

## 1. 设计原则与技术栈契约

### 1.1 技术栈选型
- **桌面宿主**：Tauri 2（永远以**普通用户 Medium Integrity 权限**运行；确保资源管理器拖放 UIPI、Steam Overlay 与 Discord IPC 100% 正常；关闭主窗口可最小化至系统托盘继续运行 `gamesaver-agent`）。
- **前端框架**：Vue 3.5（严格 `<script setup lang="ts">`）+ TypeScript 5/6 (`strict: true`) + Vite。
- **状态管理**：**Pinia**（按领域切分为 5 个独立 Store，彻底消灭 `App.vue` 全局状态大泥球）。
- **样式与无头组件原语**：
  - **Tailwind CSS v4**：基于 `@theme` 定义语义化设计 Token，禁止编写跨页全局裸选择器。
  - **Reka UI**（`Dialog` / `AlertDialog` / `Popover` / `DropdownMenu` / `Tabs` / `Select` / `Tooltip` / `Switch` / `Collapsible`）：所有弹层、菜单与对话框默认经 Portal 挂载到 `body` 并自带视口碰撞检测与焦点陷阱，**从架构上根治容器 `overflow: hidden` 裁切菜单与弹窗堆叠冲突**。
  - **图标库**：`lucide-vue-next`。

### 1.2 视觉语言与设计 Token
延续玩家熟悉的 **Steam / Playnite 现代深色游戏库** 质感，同时提高信息密度与层次清晰度：
- **表面层级**：`--bg-canvas: #0B1018`（全局底色）、`--bg-rail: #0F1622`（左侧游戏轨）、`--bg-surface: #141D2B`（主卡片）、`--bg-elevated: #1B273A`（悬停/弹层）、`--border-subtle: rgba(148, 163, 184, 0.14)`。
- **状态语义色**：
  - 守护就绪 / 运行中：`--accent-guard: #22C55E`
  - 游戏中热备脉动 / 同步进行：`--accent-live: #38BDF8`
  - 待确认规则 / 本地脏档：`--accent-warn: #F59E0B`
  - DAG 分叉冲突 / 校验损坏：`--accent-danger: #F43F5E`
  - 主动作强调色：`--accent-primary: #3B82F6`

### 1.3 前端工程红线
1. **单文件规模上限**：任意 `.vue` 组件严格控制在 **≤ 400 行**，超出必须拆分为特性子组件或 Composable。
2. **零原生浏览器弹窗**：严禁使用 `window.confirm` / `window.alert` / `window.prompt`，所有二次确认统一走 Reka UI `AlertDialog`。
3. **事件驱动局部刷新**：禁止“任何后端变动都全页重新拉取所有接口并闪白”，一律通过强类型事件做定向局部 Patch。

---

## 2. 全局信息架构与页面拓扑

### 2.1 应用主壳线框图（三区布局）

```text
┌────────────────────────────────────────────────────────────────────────────────────────┐
│ [Logo] GameSaver    [ 游戏库 ]  [ 云同步 ]  [ 设置 ]  ([ 本体云库* ])   [+ 添加/扫描] [⌘K] │ 48px 顶栏
├──────────────────────┬─────────────────────────────────────────────────────────────────┤
│ [ 筛选游戏...      ] │                                                                 │
│ [全部 24][守护][需处理2]│                 主工作区（Router / Active View）                │
│ ──────────────────── │                                                                 │
│ ● 艾尔登法环    [运行]│   • 未选游戏：游戏库卡片总览 + 一键零拷贝扫描横幅                  │
│   空洞骑士      [绿] │   • 选中游戏：游戏详情工作台（Hero + 横幅槽 + 3 Tab）              │
│ ⚠ 某新独立游    [待审]│   • 云同步页：多云后端卡片 + E2E 加密锁 + 实时传输队列             │
│ ! 赛博朋克2077  [冲突]│   • 设置页：Daemon 诊断 + 热备/保留策略 + 知识库 + 扩展开关         │
│   蔚蓝          [绿] │                                                                 │
│                      │                                                                 │
├──────────────────────┴─────────────────────────────────────────────────────────────────┤
│ ● Daemon 内核遥测就绪 (0.04% CPU)   │  最近事件：艾尔登法环 12s 前已自动热备   │ 🔒 WebDAV │ 28px 底部状态条
└────────────────────────────────────────────────────────────────────────────────────────┘
  *注：「本体云库」仅在设置中手动启用可选扩展 `body-archive-ext` 后出现，默认保持主导航极简。
```

### 2.2 视图与路由关系图

```mermaid
flowchart LR
    SHELL["AppShell (顶栏 + 左轨 + 底部 Daemon 状态条)"] --> LIB["LibraryOverview\n(未选游戏：封面网格 + 一键扫描入口)"]
    SHELL --> WB["GameWorkbench\n(选中游戏：核心工作台)"]
    SHELL --> SYNC["SyncCenterPage\n(多云后端 + E2E 加密 + 传输队列 + 全局冲突)"]
    SHELL --> SET["SettingsPage\n(Daemon 服务诊断 + 热备策略 + 知识库 + 扩展开关)"]
    SHELL -.->|"可选扩展启用时"| BODY["BodyArchivePage\n(便携游戏本体打包与云库)"]

    WB --> T1["Tab 1: BranchTimelineTab\n(周目分支切换 + 主线/可折叠热备时间线)"]
    WB --> T2["Tab 2: RuleMappingTab\n(变量规则卡片 + 注册表范围 + <steamId> 映射 + 导出 YAML)"]
    WB --> T3["Tab 3: GameEnvTab\n(原地路径重绑 + 可执行文件 + 可选本体打包卡片)"]

    SHELL --> M1["AddOrScanDialog\n(零拷贝批量扫描 / 拖入即保护)"]
    WB --> M2["ConflictResolveDialog\n(Git 双分支并排对比与三选一)"]
    WB --> M3["RuleSuggestionSheet\n(L2/L3 行为打分解释与一键采纳)"]
    T1 --> M4["SnapshotDiffDrawer\n(文件 + 注册表逐项差异透视)"]
```

---

## 3. 核心交互原型设计

### 3.1 原型 A：游戏详情工作台（`GameWorkbench`）

```text
┌────────────────────────────────────────────────────────────────────────────┐
│ [封面缩略]  ELDEN RING                      [Steam · 1245620]  [目录] [⚙]  │
│            ● 运行中 · 12秒前已自动热备 (autosave)                           │
│            [ ▶ 启动游戏 / 运行中不可重复启动 ]   [ 📸 立即手动快照 ]          │
├────────────────────────────────────────────────────────────────────────────┤
│ ⚠ [最高优先级动态横幅槽 — 最多显示 1 条]                                     │
│   例1(冲突)：检测到与「ROG-Ally」产生存档分叉 · [ 对比两个分支并解决 → ]     │
│   例2(学习)：首次游玩识别到 2 处存档位置（置信度 94%）· [ 查看依据并启用 → ] │
│   例3(脏档)：检测到本地存档有未提交改动（1 个文件）· [ 立即快照 ]            │
├────────────────────────────────────────────────────────────────────────────┤
│ [ 时间线与周目分支 ]    [ 存档规则与跨机映射 (2) ]    [ 路径与环境 ]         │
├────────────────────────────────────────────────────────────────────────────┤
│ 分支：[ ⑂ main (当前) ▾ ]  [ + 新建周目分支 ]        云状态：● 已与 R2 同步  │
│                                                                            │
│  ●  [当前基线] 2026-12-20 22:18 · 退出自动提交 (exit)                      │
│  │  2 个文件 · 14.2 MB (FastCDC 增量 +184 KB)   [📌] [差异] [恢复]          │
│  │                                                                         │
│  ├── ▸ 展开本次游玩期间的 3 条自动热备 (autosave · 21:15 ~ 22:05)           │
│  │                                                                         │
│  ●  2026-12-20 20:40 · 📌 里程碑「女武神战前」 (manual)                     │
│  │  2 个文件 · 14.1 MB (增量 +210 KB)           [取消📌] [差异] [恢复]      │
│  │                                                                         │
│  ●  2026-12-19 23:10 · 退出自动提交 (exit) · 来源设备: Office-PC           │
└────────────────────────────────────────────────────────────────────────────┘
```

- **设计亮点**：
  - 游戏中产生的高频 `autosave` 默认按会话折叠为一行，避免淹没主线时间线；玩家若遇游戏闪退/坏档，一键展开即可恢复 5 分钟前的无锁热备！
  - `stored_bytes` 直接直观展示 FastCDC 增量体积（如 `14.2 MB → 实际仅增 +184 KB`），把底层混合 CAS 的优势转化为用户看得见的安心感。

### 3.2 原型 B：Git 双分支冲突对比弹窗（`ConflictResolveDialog`）

```text
┌────────────────────────────────────────────────────────────────────────────┐
│ ⑂ 检测到多设备存档分叉：ELDEN RING (main 分支)                        [✕]  │
│ 您的两台设备在离线状态下各自推进了进度。GameSaver 未覆盖任何数据。           │
├─────────────────────────────────────┬──────────────────────────────────────┤
│ 💻 本机进度 (Desktop-Home)          │ ☁ 远端进度 (ROG-Ally · conflict/...)  │
│ 最后保存：2026-12-20 22:10           │ 最后保存：2026-12-20 21:45            │
│ 相对共同祖先变化：                   │ 相对共同祖先变化：                    │
│  ~ ER0000.sl2 (+128 KB)             │  ~ ER0000.sl2 (+64 KB)               │
│  + ER0000.sl2.bak                   │  (注册表无变化)                       │
├─────────────────────────────────────┴──────────────────────────────────────┤
│ 选择后续推进方式（另一条进度仍会永久保留在历史分支中，随时可切回）：         │
│  [ 沿本机进度继续 ]    [ 采纳远端进度（先备份本机） ]   [ 拆成独立分支并存 ] │
└────────────────────────────────────────────────────────────────────────────┘
```

### 3.3 原型 C：L2/L3 零阻断规则确认抽屉（`RuleSuggestionSheet`）

当未知游戏首次游玩退出，或持续自适应监测发现新存档槽位/DLC 路径时，不打断用户当前页面，只在侧栏显示琥珀提示点，并在详情页顶部展示确认条；点开抽屉后呈现**透明可解释的 L3 行为打分依据**：
- 展示归一化后的跨机变量模板（如 `<winLocalAppDataLow>/PixelForge/StarQuest` 与 `<hkcu>\Software\PixelForge\StarQuest`），副行展示本机展开路径与一键「打开目录」。
- 每条命中的文件/目录旁带可悬停/展开的中文打分因子胶囊：
  - `+35 原子替换写 (.tmp→.sav)`、`+25 稳定游玩期多次覆写`、`已自动过滤 184 个启动期着色器/日志噪声`。
- 用户可勾选/取消任意条目，点击「确认并启用保护」或「忽略本次发现」。

### 3.4 原型 D：零拷贝添加与全盘扫描弹窗（`AddOrScanDialog`）

彻底取代旧版 4 步复制向导，压缩为**单步毫秒级弹窗**：
1. **自动扫描标签页**：列出自动探测到的 Steam / Epic / GOG 库与用户指定的本地游戏根，扫描结果列表按三类标色：
   - 绿色徽章 `L0 知识库命中 (95%)` / `L1 引擎直通 (88%)`：勾选即直接开启保护，无需学习；
   - 蓝色徽章 `首次游玩自动学习`：勾选直接入库可玩，下次正常玩完一次即自动产出规则。
2. **单个目录 / exe 拖放区**：拖入目录瞬间执行只读 `probe`，展示识别结果与主程序下拉框，点击「加入游戏库」**0 秒完成，零字节本体复制**。

---

## 4. 前端目录结构与 Pinia Store 分层

### 4.1 `ui/src/` 模块划分

```text
ui/src/
├── main.ts
├── App.vue                         # 极薄外壳（< 120 行：挂载 Shell、全局 Toast 与快捷键）
├── styles/
│   └── main.css                    # Tailwind v4 `@import "tailwindcss";` + `@theme` 暗色 Token
├── api/
│   ├── types.ts                    # 与 Rust serde 对齐的强类型 DTO 与 AppErrorPayload
│   ├── commands.ts                 # 全部 Tauri invoke 强类型封装（单一出口，供契约测试扫描）
│   └── events.ts                   # 全部 Tauri listen 事件订阅与类型映射（单一出口）
├── stores/
│   ├── library.ts                  # useLibraryStore
│   ├── session.ts                  # useSessionStore
│   ├── vault.ts                    # useVaultStore
│   ├── sync.ts                     # useSyncStore
│   └── settings.ts                 # useSettingsStore
├── components/ui/                  # Reka UI 薄封装（AppDialog, AppAlertDialog, AppDropdown, AppTabs, AppBadge）
└── features/
    ├── shell/                      # TopBar.vue, GameRail.vue, DaemonStatusBar.vue, CommandPalette.vue
    ├── onboarding/                 # AddOrScanDialog.vue, ScanResultList.vue
    ├── workbench/                  # GameWorkbench.vue, GameHero.vue, WorkbenchBannerSlot.vue,
    │                               # BranchTimelineTab.vue, SnapshotRow.vue, SnapshotDiffDrawer.vue,
    │                               # RuleMappingTab.vue, RuleSuggestionSheet.vue, ConflictResolveDialog.vue
    ├── sync/                       # SyncCenterPage.vue, RemoteConfigDialog.vue, E2eRecoveryKeyDialog.vue, TransferDrawer.vue
    ├── settings/                   # SettingsPage.vue, DaemonDiagnosticCard.vue, ManifestUpdateCard.vue
    └── body-ext/                   # 可选扩展按需懒加载：BodyArchivePage.vue, GameBodyCard.vue
```

### 4.2 五大 Pinia Store 精确契约

```ts
// 1. useLibraryStore — 游戏清单、零拷贝扫描与侧栏筛选
interface LibraryState {
  games: GameListItem[];                 // 轻量列表项：id, name, coverUrl, activeBranch, ruleState, syncBadge
  selectedGameId: string | null;
  searchQuery: string;
  filter: "all" | "guarded" | "attention"; // attention = 有冲突 || 有待审规则建议 || 脏档/异常
  loading: boolean;
}
// Actions: loadGames(), scanDirectory(dir), probeSingleGame(target), registerGamesBatch(items), removeGameRef(gameId)

// 2. useSessionStore — Daemon 遥测连通性与游戏实时运行态
interface SessionState {
  daemonStatus: "connected" | "disconnected" | "reconnecting" | "service_missing";
  daemonMeta: { version: string; rssBytes: number; ioProvidersActive: boolean } | null;
  activeSessions: Record<string, ActiveSessionView>; // gameId -> { sessionId, pid, mode, startedAt, lastAutosaveAt }
  recentFeed: LiveActivityItem[];        // 最近 20 条热备/启动/退出脉动，驱动底部状态条
}
// Actions: attachEventListeners(), launchGame(gameId), reconnectDaemon()

// 3. useVaultStore — 当前选中游戏的时间线、分支、规则与 Diff（带 generation 防竞态）
interface VaultState {
  loadedGameId: string | null;
  loadGeneration: number;
  activeRule: SaveRuleDocument | null;
  pendingSuggestions: RuleSuggestionView[];
  branches: BranchInfo[];
  snapshotsByBranch: Record<string, SnapshotSummary[]>;
  workspaceDiff: WorkspaceDiff | null;
  busyGameIds: Set<string>;              // 防止对同一游戏并发点击恢复/切分支
}
// Actions: loadGameWorkbench(gameId), commitManualSnapshot(gameId, note, pin),
//          createBranch(gameId, name), switchBranch(gameId, branch), restoreSnapshot(gameId, snapshotId),
//          inspectSnapshotDiff(fromId, toId), acceptSuggestion(id), dismissSuggestion(id), exportLudusaviYaml(gameId)

// 4. useSyncStore — 多云后端、E2E 解锁态、冲突对比与 Packfile 传输队列
interface SyncState {
  remotes: SyncRemoteSummary[];
  e2eLockedRemoteIds: Set<string>;       // 需用户输入同步口令解锁的远端
  syncStatusByGame: Record<string, SyncStatusReport>;
  activeTransfers: TransferTaskView[];   // Packfile 增量推送/拉取进度
  openConflictModal: { gameId: string; localBranch: string; conflictBranch: string } | null;
}
// Actions: loadRemotes(), saveRemoteConfig(req), unlockE2e(remoteId, passphrase),
//          syncGameNow(remoteId, gameId), fetchConflictComparison(...), resolveConflict(...)

// 5. useSettingsStore — 策略配置、知识库与可选扩展开关
interface SettingsState {
  hotSnapshotEnabled: boolean;
  hotSnapshotCooldownSec: number;
  retentionPolicy: RetentionPolicy;
  manifestInfo: { entryCount: number; etag: string | null; compiledAt: number } | null;
  bodyArchiveExtensionEnabled: boolean;  // ADR-007：控制顶栏「本体云库」与详情页本体卡片显隐
  customEnginePluginsDir: string | null;
}
```

---

## 5. Tauri 2 前后端强类型 IPC 与事件流契约

### 5.1 统一错误模型
所有 Tauri Command 失败一律返回结构化 JSON（禁止裸拼英文错误栈直出 UI）：
```ts
export interface AppErrorPayload {
  code:
    | "GAME_NOT_FOUND"
    | "GAME_RUNNING"
    | "FILE_LOCKED"
    | "CLOUD_CONFLICT"
    | "CORRUPTED_CAS"
    | "E2E_LOCKED"
    | "DAEMON_UNAVAILABLE"
    | "VALIDATION_ERROR"
    | "REMOTE_RATE_LIMITED"
    | "INTERNAL";
  message: string;           // 面向用户的清晰中文提示
  recoverable: boolean;      // UI 据此决定是否显示「重试 / 打开诊断」按钮
  detail?: string;           // 折叠展示的技术细节（如持锁进程名、哈希值）
}
```

### 5.2 核心 Tauri Command 契约表（`ui/src/api/commands.ts` ↔ `crates/app-tauri`）

| 分组 | Command 名称 | 核心入参 → 返回值 |
| :--- | :--- | :--- |
| **Library** | `library_list_games` | `() → GameListItem[]` |
| | `library_scan_directory` | `{ dir: string } → ScannedGamePreview[]`（零拷贝 L0/L1 预判） |
| | `library_register_games` | `{ items: RegisterGameInput[] } → GameRecord[]` |
| | `library_update_install_root` | `{ gameId, newRoot } → void` |
| | `library_remove_game_ref` | `{ gameId, deleteLocalSnapshots: boolean } → void` |
| **Vault** | `vault_get_workbench` | `{ gameId } → GameWorkbenchBundle`（单次聚合返回规则/分支/最近快照/脏状态/建议） |
| | `vault_commit_snapshot` | `{ gameId, note?, pin?, force? } → SnapshotSummary \| null` |
| | `vault_list_snapshots` | `{ gameId, branch?, limit, offset } → SnapshotSummary[]` |
| | `vault_diff_snapshots` | `{ fromId, toId } → SnapshotDiff` |
| | `vault_create_branch` | `{ gameId, name, fromSnapshotId? } → void` |
| | `vault_switch_branch` | `{ gameId, targetBranch } → RestoreReport` |
| | `vault_restore_snapshot` | `{ gameId, snapshotId } → RestoreReport` |
| | `vault_apply_rule` | `{ gameId, ruleYaml, suggestionId? } → string` |
| | `vault_dismiss_suggestion` | `{ suggestionId } → void` |
| | `vault_export_ludusavi_yaml` | `{ gameId } → string` |
| | `vault_set_steam_id_override` | `{ gameId, steamId: string \| null } → void` |
| | `vault_verify_and_gc` | `{ gameId?, runGc, policy? } → { gc?: GcReport, scrub: ScrubReport }` |
| **Session** | `session_launch_game` | `{ gameId, bypassConflictCheck?: boolean } → LaunchOutcome` |
| | `session_list_active` | `() → ActiveSessionView[]` |
| **Sync** | `sync_list_remotes` | `() → SyncRemoteSummary[]` |
| | `sync_save_remote` | `{ config: RemoteConfigInput } → SyncRemoteSummary` |
| | `sync_test_remote` | `{ remoteId } → RemoteHealthReport` |
| | `sync_unlock_e2e` | `{ remoteId, passphrase } → void` |
| | `sync_inspect_game` | `{ remoteId, gameId, branch } → SyncStatusReport` |
| | `sync_run_game` | `{ remoteId, gameId, branch } → SyncExecutionReport` |
| | `sync_get_conflict_comparison` | `{ gameId, localBranch, conflictBranch } → ConflictComparisonView` |
| | `sync_resolve_conflict` | `{ remoteId, gameId, choice: ConflictResolutionChoice } → RestoreReport` |
| | `sync_bootstrap_new_machine` | `{ remoteId, autoMatchInstalled: boolean } → BootstrapReport` |
| **Daemon & Settings** | `daemon_get_status` | `() → DaemonStatusView` |
| | `daemon_reconnect` | `() → DaemonStatusView` |
| | `settings_get` / `settings_update` | `AppSettings` |
| | `manifest_refresh_upstream` | `() → ManifestRefreshStatus` |
| **Optional Body Ext** | `body_ext_package_game` / `body_ext_list_remote` / `body_ext_install` | 仅启用扩展时暴露，复用同一 `RemoteStorage` 与任务事件流 |

### 5.3 后端向前端实时推送事件流（`ui/src/api/events.ts`）

| Event 名称 | Payload 关键字段 | 前端消费行为 |
| :--- | :--- | :--- |
| `daemon://status-changed` | `{ status, version?, rssBytes?, ioProvidersActive }` | 更新底部状态条；断开时展示轻量重连入口 |
| `session://started` | `{ sessionId, gameId, pid, mode, launchedExternally }` | 侧栏与 Hero 点亮绿色运行脉动（含“外部启动已自动接管”提示） |
| `session://hot-snapshot` | `{ gameId, snapshotId, createdAt, storedBytes }` | Hero 刷新“刚刚已自动热备”徽章；若当前正在看该游戏则静默插入折叠热备计数 |
| `session://exited` | `{ sessionId, gameId, exitSnapshotId?, hadTelemetryGap }` | 熄灭运行脉动，刷新主线时间线首条与工作区脏状态 |
| `rule://suggestion-ready` | `{ gameId, suggestionId, confidence, scopeCount }` | 侧栏增加琥珀提示点；详情页立刻出现规则确认横幅 |
| `vault://workspace-changed` | `{ gameId, headSnapshotId, activeBranch }` | 若 `vaultStore.loadedGameId === gameId` 则精准局部更新分支/时间线 |
| `sync://transfer-progress` | `{ transferId, gameId, direction, stage, doneBytes, totalBytes }` | 底部状态条与传输抽屉平滑推进进度（节流 150ms） |
| `sync://conflict-detected` | `{ gameId, localBranch, conflictBranch, remoteDeviceName }` | 侧栏亮起冲突红点；详情页置顶分叉横幅；若正在平台内启动则直接弹 `ConflictResolveDialog` |
| `sync://completed` | `{ gameId, remoteId, result, tipSnapshotId }` | 更新游戏同步绿标并清除传输项 |

---

## 6. 前端质量保障与契约验证

1. **前后端 IPC 静态契约守卫（Rust 集成测试）**：在 `crates/app-tauri/tests/ipc_contract.rs` 自动解析 `ui/src/api/commands.ts` 与 `ui/src/api/events.ts`，静态断言前端调用的每一个 Command 名、参数键名、Event 名与 Rust `tauri::generate_handler!` 及事件常量 **100% 双向一致**，避免运行时拼写漂移。
2. **Pinia + Reka UI 真实 DOM 测试（Vitest + `@vue/test-utils`）**：
   - 必须覆盖全部关键闭环：零拷贝扫描批量入库、外部启动 `session://started → session://hot-snapshot → session://exited` 实时状态联动、L3 规则建议采纳/剔除、`BranchTimelineTab` 切分支与折叠 `autosave`、`ConflictResolveDialog` 三种解决路径、以及多云 E2E 口令解锁流程。
   - 专门验证 Reka UI Portal 弹层与下拉菜单在受限父容器（`overflow: hidden`）内不被裁切。
3. **竞态防护测试**：快速在游戏 A / 游戏 B 之间切换详情页时，验证 `loadGeneration` 丢弃迟到的游戏 A 响应，确保界面永不串台。
