# GameSaver Next-Gen：存档识别与管理重构架构设计文档

> **文档状态**：Architecture Design Baseline (v1.0)  
> **编写日期**：2026-12-20  
> **适用范围**：面向全新重构的 Windows 桌面端游戏存档识别、版本管理与多端云同步平台（聚焦最核心的存档引擎，兼顾独立可选的游戏本体扩展模块）

---

## 1. 背景、目标与架构决策（ADR Summary）

### 1.1 目标定位与边界
本方案抛开既有实现包袱，基于 **Windows 管理员权限可用** 与 **外部成熟开源生态自由引入** 两个前提，从第一性原理重新设计游戏存档的**识别、守护、版本化与跨设备同步**系统。

- **核心服务对象**：以单机、独立、便携解压及无强内核反作弊游戏为主，同时兼容主流平台（Steam / Epic / GOG 等）单机游戏。
- **分发与合规底线**：**零杀软误报**、**不依赖自签内核驱动**、**不做侵入式 DLL 注入或 API Hook**，把 Windows 原生内核观测能力和开源生态用到极致。

### 1.2 核心非目标（Non-Goals）
为防止架构熵增和边缘兼容灾难，明确排除以下方向：
1. **不做自定义内核 MiniFilter 驱动**：规避 EV 证书/WHQL 签名成本与蓝屏/反作弊拦截风险。
2. **不做用户态 DLL 注入 / Detours / USVFS 重定向**：规避 Defender 与杀软启发式误报，避免污染游戏进程地址空间。
3. **不做 NTFS Junction / Symlink 强制目录重定向**：MB 级存档用本地 CAS 原子替换只需数十毫秒，Junction 带来的兼容性坑（游戏 `rmdir + mkdir` 销毁链接、单文件无法建目录链接、重解析点冲突）收益成本比极差。
4. **不做重度 Windows VSS 卷影与危险的“游戏中热读档”**：仅在游戏运行中对无锁文件做防抖热快照，避免游戏内存态与磁盘态撕裂导致坏档。
5. **不强依赖云端 AI / LLM 判别**：识别核心保持 100% 本地确定性、可解释、可离线运行。

### 1.3 已收敛的关键架构决策（ADR 汇总）

| ADR 编号 | 决策主题 | 选定方案 | 核心收益 |
| :--- | :--- | :--- | :--- |
| **ADR-001** | 进程权限形态 | **三段式 C/S 权限分离**：极简 Rust Windows Service（只读内核遥测） ↔ 普通权限后台代理 ↔ 普通权限桌面 UI | 零后续 UAC 弹窗；拖放（UIPI）与 Steam/Discord IPC 100% 正常；游戏永远以普通权限启动；杜绝 SYSTEM 服务混淆代理提权风险 |
| **ADR-002** | 存档接管范式 | **原地守护 + 内容寻址版本库 + 后台常驻进程感知** | 100% 兼容原游戏目录结构；脱离平台直接双击 exe/Steam 启动也能自动守护与备份 |
| **ADR-003** | 存档识别架构 | **四层漏斗（L0 Ludusavi 知识库 → L1 声明式引擎插件 → L2 纯内存三合一实时 ETW → L3 纯确定性多维行为打分）** + 分级零打扰与持续自适应 | 已知游戏免学习秒命中；未知游戏首次游玩无感学习；覆盖文件 + 注册表；规则兼容 Ludusavi YAML |
| **ADR-004** | 存储与版本引擎 | **SQLite (WAL) 元数据 + 混合 CAS（小文件 BLAKE3 整存，>4 MB 自动 FastCDC 分块 + Zstd）+ 注册表同事务快照 + 原生 Git 式多分支** | ACID 抗崩溃；大单体存档极高去重率；多周目/槽位原生支持；注册表与文件统一治理 |
| **ADR-005** | 运行中保护与迁移 | **退出主提交 + ETW 驱动游戏中无锁静默热快照（`autosave`）+ 跨机/跨账号 `<steamId>` 变量重映射** | 防长局闪退丢进度；无 VSS 重度复杂度；换机/换号/正版与模拟层无缝互通 |
| **ADR-006** | 云同步与冲突模型 | **Apache OpenDAL 多云后端 + 百度网盘适配器 + Packfile 块级增量 + 可选客户端 E2E 加密 + Git 式 DAG 分叉冲突模型** | 块级省流且抗网盘高频限速/风控；多机并发永不静默覆写，自动保留分叉分支 |
| **ADR-007** | 本体与存档关系 | **彻底解耦**：默认零拷贝引用原路径秒级纳管；便携游戏本体打包与云游戏库降级为独立可选扩展模块 | 接入 50 GB 游戏耗时从分钟级降至毫秒级，不与 Steam/Epic 安装目录冲突 |
| **ADR-008** | 前端技术栈与信息架构 | **Tauri 2 + Vue 3 + TypeScript + Pinia + Tailwind CSS v4 + Reka UI**：延续 Steam/Playnite 式暗色游戏库视觉气质，彻底推倒重做信息架构（零阻断秒接入 + 多周目分支时间线 + 实时守护脉动 + Git 双分支冲突卡 + 可选本体插件页） | 无头原语（Portal/碰撞检测）根治弹层裁切与样式串扰；Pinia 彻底消灭巨型单文件状态同步负担 |

---

## 2. 全局系统架构与模块划分

### 2.1 系统总览图

```mermaid
flowchart TB
    subgraph Kernel["Windows 内核层（原生只读遥测，零自签驱动）"]
        ETW_P["Microsoft-Windows-Kernel-Process"]
        ETW_F["Microsoft-Windows-Kernel-File"]
        ETW_R["Microsoft-Windows-Kernel-Registry"]
    end

    subgraph Daemon["gamesaver-daemon (Windows Service · 最小特权)"]
        SENSOR["etw-sensor\n纯内存实时流消费 & 进程树过滤"]
        PIPE_S["ACL Named Pipe Server\n(SDDL 限定当前交互用户)"]
    end

    subgraph UserSession["当前登录用户会话 (Medium Integrity · 普通权限)"]
        subgraph Agent["gamesaver-agent / core (常驻托盘与核心引擎)"]
            PIPE_C["IPC Client"]
            REC["rule-engine\nL0 知识库 + L1 引擎插件 + L3 行为打分"]
            LIFE["session-orchestrator\n启动/退出/热快照/脏档状态机"]
            VAULT["save-vault\nSQLite(WAL) + Hybrid CAS + 注册表引擎"]
            SYNC["sync-engine\nPackfile + E2E 加密 + DAG 冲突"]
            BODY["body-archive-ext\n(可选解耦模块：本体打包/云商店)"]
        end
        UI["gamesaver-app\n(Tauri / 桌面前端 UI)"]
        GAME["被守护游戏进程树\n(永远以普通用户权限运行)"]
    end

    subgraph External["外部知识与多云存储"]
        MANIFEST["Ludusavi / PCGamingWiki Manifest\n(内嵌 + ETag 增量更新)"]
        REMOTE["OpenDAL (WebDAV / S3 / R2 / OSS / OneDrive / SMB)\n+ 百度网盘专用适配器"]
    end

    ETW_P & ETW_F & ETW_R --> SENSOR
    SENSOR --> PIPE_S
    PIPE_S <-->|"Protobuf / Postcard\n双向控制与事件流"| PIPE_C
    PIPE_C --> LIFE & REC
    MANIFEST --> REC
    UI <--> Agent
    LIFE -.->|"普通权限 CreateProcess"| GAME
    LIFE --> VAULT
    REC --> VAULT
    VAULT <--> SYNC
    SYNC <--> REMOTE
    BODY -.->|"共享远端驱动与排除规则"| REMOTE
```

### 2.2 Cargo Workspace 分层结构

```text
gamesaver-v2/
├── Cargo.toml
├── crates/
│   ├── ipc-proto/          # Daemon ↔ Agent 协议定义（消息体、版本握手、错误码）
│   ├── etw-sensor/         # 纯内存三合一实时 ETW 引擎（Process / File / Registry 聚合）
│   ├── daemon/             # Windows Service 宿主（SCM 生命周期、ACL Named Pipe、看门狗）
│   ├── rule-engine/        # L0 Ludusavi Manifest、L1 YAML 引擎插件、L3 确定性行为打分、路径模板解析
│   ├── save-vault/         # SQLite(WAL) 元数据、Hybrid CAS (BLAKE3+FastCDC+Zstd)、注册表快照、原子恢复、GC
│   ├── sync-engine/        # OpenDAL 多后端、百度网盘适配器、Packfile 打包、E2E 加密、Commit DAG 合并与冲突
│   ├── session-runtime/    # 游戏发现（Steam/Epic/GOG/本地）、会话状态机、游戏中防抖热快照、锁文件检测
│   ├── body-archive-ext/   # 完全解耦的可选模块：便携游戏本体 ZIP/Pack 打包、云商店目录与安装
│   └── app-tauri/          # 普通权限桌面 GUI + 系统托盘常驻宿主
├── rules/
│   ├── manifest/           # 内嵌 Ludusavi Manifest 快照（定期随版更新 + 运行时增量同步）
│   └── engines/            # L1 声明式引擎与模拟层规则（unity.yaml, unreal.yaml, emu-goldberg.yaml ...）
└── ui/                     # 桌面前端应用
```

### 2.3 核心外部依赖选型矩阵

| 领域 | 推荐依赖 / 标准 | 用途 | 选型理由与风险控制 |
| :--- | :--- | :--- | :--- |
| **实时内核 ETW** | `ferrisetw` + `windows` (Win32 API) | 进程内 `StartTraceW` / `OpenTraceW` / `ProcessTrace` 消费三大内核 Provider | 纯内存流式解析，彻底消灭 `logman` 子进程与数百 MB `.etl` 落盘；消费回调内不做重计算，通过有界通道异步分发 |
| **Windows 系统接口** | `windows` (微软官方 Crate) + `windows-service` | SCM 服务注册、SDDL Named Pipe、Restart Manager 文件锁检测、`winreg` 注册表读写 | 官方维护、零额外运行时依赖 |
| **外部存档知识库** | **Ludusavi Manifest** (MIT) | 内嵌 20,000+ 游戏的文件与注册表存档路径规则 | 聚合 PCGamingWiki 与 Steam Cloud，开源活跃；规则格式本身可作为本系统导出标准 |
| **PE 二进制解析** | `pelite` / `goblin` | 提取游戏 exe 的 `ProductName` / `CompanyName` / `FileDescription` | 用于精准匹配 L0 知识库及推导 Unity/自研游戏目录名，不执行目标二进制 |
| **元数据数据库** | `rusqlite` (bundled SQLite, WAL + `FOREIGN KEYS`) | 存储游戏注册表、规则、Commit DAG、文件/注册表索引与同步状态 | 零部署成本、单文件 ACID 事务、抗异常断电 |
| **内容寻址与压缩** | `blake3` + `fastcdc` + `zstd` | 文件/块哈希、>4 MB 大文件动态分块去重、高压缩比低延迟压缩 | BLAKE3 吞吐达 GB/s 级；FastCDC 对大存档局部修改的去重率远高于固定分块 |
| **端到端加密** | `chacha20poly1305` + `argon2`（或 `age` 格式） | 可选客户端零知识加密 Packfile 与 Manifest | 防止云盘侧内容审查/误删，密钥永不离开本地安全凭据库 |
| **多云存储抽象** | **Apache OpenDAL** + 自研百度网盘适配器 | 统一 WebDAV / S3 / R2 / OSS / OneDrive / SMB / 本地目录 / 百度网盘 | OpenDAL 生产级稳定且原生异步 Rust；百度网盘通过同一 4 原语 Trait 接入 |
| **规则匹配与序列化** | `globset` + `serde` + `serde_yaml` + `postcard` | 声明式规则解析、高效路径 glob 过滤、Named Pipe 零拷贝级二进制编解码 | 规则人类可读，IPC 传输极低 CPU 占用 |

---

## 3. C/S 权限分离与 `gamesaver-daemon` 设计

### 3.1 为什么采用“只读遥测服务 + 普通权限用户代理”
桌面端直接以管理员运行会导致 UIPI 阻断资源管理器拖放、游戏继承管理员权限破坏 Steam/Discord IPC、且每次启动弹 UAC。更关键的是，如果让 `LocalSystem` 服务直接替用户读写 `%APPDATA%` 或游戏目录，极易引入**符号链接混淆代理提权漏洞（Confused Deputy）**，且系统服务默认没有当前用户的 `HKCU` 映射和网络凭据。

因此本架构强制执行**最小权限切分**：
1. **`gamesaver-daemon`（Windows Service）只做只读观测**：
   - 仅运行 ETW 实时内核会话（进程、文件、注册表）和轻量过滤。
   - **永不**写游戏目录、**永不**修改用户注册表、**永不**替用户启动游戏、**永不**访问用户云盘 Token。
2. **`gamesaver-agent`（当前用户普通权限后台代理，随托盘驻留）负责一切读写与决策**：
   - 持有完整的 `%APPDATA%` / `HKCU` / 凭据库 / Steam IPC 上下文。
   - 接收 Daemon 推送的结构化内核事件，执行识别打分、CAS 快照、热备、恢复与云同步。
   - 即使 GUI 主窗口关闭，Agent 仍可在托盘轻量待命（内存 < 25 MB），实现脱离平台启动游戏的无感守护。

### 3.2 Named Pipe 安全与通信契约
- **管道名称**：`\\.\pipe\GameSaverNext.Telemetry.v1`
- **访问控制（SDDL）**：服务创建管道时动态查询当前交互桌面会话用户 SID（或允许 `Interactive Users` + 连接时通过 `GetNamedPipeClientProcessId` 校验客户端进程令牌 SID 与会话 ID），拒绝跨会话/低完整性沙箱接入。
- **单向流控与背压**：Daemon 内部为每个订阅连接维护固定容量环形缓冲（如 8,192 条事件，~4 MB）；若客户端极端卡顿导致溢出，Daemon 丢弃低优先级读事件并发送 `TelemetryGap { dropped_count }` 标记，触发客户端在会话结束时自动补做一次轻量目录扫描兜底。

```mermaid
sequenceDiagram
    participant OS as Windows Kernel ETW
    participant D as gamesaver-daemon (Service)
    participant A as gamesaver-agent (User)
    participant G as Game Process (User)

    A->>D: Connect Named Pipe + Handshake(protocol_v1, user_sid)
    A->>D: SubscribeWatchlist(known_exe_paths, protected_scope_prefixes)
    Note over D: 平时仅监听 Kernel-Process (~0.1% CPU)

    G-->>OS: 用户从桌面/Steam 或平台启动游戏
    OS->>D: ProcessStart(pid, ppid, image_path, cmdline)
    D->>D: 匹配 Watchlist → 自动激活该进程树 File+Registry 过滤
    D->>A: Event::GameSessionDetected(game_id, root_pid, exe_path)
    A->>A: 若该游戏未配置规则，自动进入 L2 静默学习模式；若已配置，进入守护态

    loop 游戏运行期
        G-->>OS: WriteFile / Rename / Close / RegSetValue
        OS->>D: Raw ETW Event
        D->>D: 按 tracked_pids + 噪声前置黑名单过滤
        D->>A: Event::FileCommit / RegistryWrite (批量 200ms 聚合)
        A->>A: 守护态：命中存档且静默 5s 无锁 → 触发 autosave 热快照
    end

    G-->>OS: 进程树最后一个进程退出
    OS->>D: ProcessStop(all tracked pids exited)
    D->>A: Event::GameSessionExited(game_id, summary)
    A->>A: 校验句柄释放 → 提交正式 exit 快照 → 触发后台增量云同步
```

---

## 4. 四层漏斗存档识别引擎

### 4.1 识别决策流

```mermaid
flowchart TD
    ADD["零拷贝添加游戏 / 全盘扫描发现"] --> L0{"L0: Ludusavi Manifest 匹配\n(AppID / GOG ID / PE 元数据 / 目录名)"}
    L0 -->|"高置信命中"| INSTANT["免学习直接生效\n(文件 + 注册表规则立即保护)"]
    L0 -->|"未命中 / 低置信歧义"| L1{"L1: 声明式引擎 & 模拟层插件\n(Unity / UE / Ren'Py / RPGM / KiriKiri / Goldberg 等)"}
    L1 -->|"高置信命中且定位到具体子目录"| INSTANT
    L1 -->|"仅命中引擎线索 / 完全未知"| L2["直接入库可玩（不阻断用户）\n首次正常游玩时自动开启 L2 三合一实时 ETW"]
    L2 --> L3["游戏退出后运行 L3 纯确定性多维行为打分引擎"]
    L3 --> CONFIRM["展示可解释确认卡片\n(已剥离启动期噪音与系统缓存)"]
    CONFIRM --> ACTIVE["生成 Ludusavi 兼容跨机规则并激活守护"]
    INSTANT --> ADAPT["后续每次游玩轻量持续监测\n发现新存档槽位 / 新 DLC 目录 → 增量提示纳入"]
    ACTIVE --> ADAPT
```

### 4.2 L0：外部开放知识库（Ludusavi Manifest 集成）
- **数据来源**：内嵌 Ludusavi 官方 `manifest.yaml` 编译后的二进制索引（`manifest.bin`，加载耗时 < 15 ms，覆盖 20,000+ PC 游戏），支持客户端按 ETag / SHA-256 定期静默拉取上游增量更新。
- **多路召回与消歧**：
  1. **精确平台 ID**：Steam `steam_appid.txt` / `.acf` AppID、GOG `goggame-*.info`、Epic `.item` 清单 → 100% 精确命中。
  2. **可执行文件 PE 元数据**：解析主程序 `VersionInfo` 中的 `ProductName`、`CompanyName`、`InternalName` + 安装目录名，结合候选规则在本地磁盘/注册表的**实际存在性验真**（若某条候选规则对应的目录/注册表键在当前机器已存在，权重显著拉升）。
  3. **多候选歧义保护**：同名词条若无法靠平台 ID 或已有文件唯一确定，绝不盲选，自动降级交由 L1/L2 验证。

### 4.3 L1：声明式引擎 & 模拟层插件体系
把引擎指纹从硬编码逻辑彻底抽离为 `rules/engines/*.yaml` 声明式插件，新增引擎无需重新编译核心逻辑。

```yaml
# 示例：rules/engines/unity.yaml
id: engine-unity
priority: 80
detect:
  any_glob:
    - "*_Data/globalgamemanagers"
    - "*_Data/data.unity3d"
    - "UnityPlayer.dll"
extractors:
  - type: unity_global_game_managers
    source_glob: "*_Data/globalgamemanagers"
    outputs: [company_name, product_name]
candidate_scopes:
  - path: "<winLocalAppDataLow>/${company_name}/${product_name}"
    mode: directory_with_noise_filter
    exclude_dirs: ["Unity", "il2cpp", "Crashpad", "Analytics"]
    exclude_globs: ["Player.log", "Player-prev.log", "output_log.txt"]
  - registry: "<hkcu>\\Software\\${company_name}\\${product_name}"
    mode: registry_subtree
    exclude_values: ["Screenmanager *", "UnitySelectMonitor*", "unity.cloud_userid*"]
```

内置首批声明式插件覆盖：
- **主流引擎**：Unity（含 `PlayerPrefs` 注册表精确推导）、Unreal Engine 4/5（`Saved/SaveGames` 含便携与 `%LOCALAPPDATA%` 双路径）、Godot（`project.binary` / `override.cfg` 推导）、GameMaker（`data.win`）、Ren'Py（`game/saves` + `%APPDATA%\RenPy`）、RPG Maker MV/MZ/VXAce/XP、KiriKiri / Tyrano / WolfRPG / BGI / Artemis、NW.js / Electron（精准定位 `IndexedDB` / `Local Storage` / 自定义 save 目录，剥离 `GPUCache` / `Code Cache`）。
- **Steam 模拟层与主机模拟器**：Goldberg (`GSE Saves` / `Goldberg SteamEmu Saves`)、RUNE / CODEX / FLT / TENOKE / OnlineFix、以及 Yuzu/Ryujinx/RPCS3/Dolphin/PCSX2 等按 TitleID 映射的独立存档槽。

### 4.4 L2：纯内存三合一实时内核 ETW 引擎
1. **进程树实时追踪（`Kernel-Process`）**：
   - 支持 **Launcher Handoff**：当启动器 exe 退出但在 180 秒窗口内同目录下派生了真实游戏主程序，或子进程通过 `svchost` / `cmd` / Steam 转交启动，自动延续归属到同一会话。
   - **脱离平台自动感知**：Daemon 维护已入库游戏 exe 规范路径哈希表；用户哪怕直接双击桌面图标启动，10 ms 内即可激活该游戏会话。
2. **文件事务重建（`Kernel-File`）**：
   - 在内存维护 `FileObject -> CanonicalPath` 映射表，捕获 `Create`、`Write`、`SetInformation(Rename/Delete)`、`Cleanup/Close`。
   - 将底层原子替换操作（例如 `Create(slot1.tmp) -> Write(128KB) -> Rename(slot1.tmp -> slot1.sav)` 或 `Rename(slot1.sav -> slot1.bak) -> Rename(slot1.tmp -> slot1.sav)`）归并为高层语义事件 `AtomicReplace(target = slot1.sav, bytes = 128KB)`。
3. **注册表写入捕获（`Kernel-Registry`）**：
   - 捕获进程树内所有 `CreateKey / SetValue / DeleteValue`，实时把内核路径 `\REGISTRY\USER\<UserSID>\Software\...` 规范化为 `<hkcu>\Software\...`。
   - 内置系统噪声过滤表（如 `Windows\CurrentVersion\Explorer`、`DirectInput`、`Multimedia`、`Classes`、`MuiCache`），只保留游戏自有配置与进度键。

### 4.5 L3：纯确定性多维行为打分引擎
当未知游戏完成一次正常游玩（或后续持续自适应监测捕获到新写入）后，L3 引擎对本次会话中进程树触及的所有落盘文件与注册表键做纯确定性打分，最终划定 `ConfirmedSave` / `SuspectedSave` / `Noise`。

#### （1）时间轴基线剥离（Startup Baseline vs. Save Burst）
设游戏进程启动时刻为 $t_0$，首次进入稳定运行态为 $t_{\text{warm}} = \min(t_0 + 45\text{s},\ t_0 + 0.35 \cdot T_{\text{session}})$：
- **启动基线期 $[t_0, t_{\text{warm}}]$**：游戏集中初始化着色器缓存、解包临时资源、创建日志文件、写显卡配置。若文件**仅**在启动基线期写入且之后再无变化，施加显著负向权重；
- **稳定游玩脉冲期 $(t_{\text{warm}}, t_{\text{end}}]$**：玩家手动保存、过关自动保存、退出保存集中发生于此。若同一批文件在 1–3 秒突发脉冲窗内完成写入并立即 `Close`，或在整个游玩期间被**多次阶段性改写**（间隔 > 15s），给予极高正向权重。

#### （2）五维确定性打分模型

对每个候选路径 $p$ 计算综合置信分 $S(p) \in [-100, 100]$：

| 维度 | 强正向信号（加分） | 强负向信号（扣分 / 一票否决） |
| :--- | :--- | :--- |
| **1. 事务与 IO 行为** | 原子替换（`.tmp -> target`）+35；读后修改写回（`Read -> Write` 同文件）+25；稳定期多次分时段覆写 +25；退出前 10s 内写入 +15 | 仅启动前 30s 写入一次且持续高频 append（典型日志）-30；总写入超 200 MB 单文件且高吞吐流式写入（录屏/着色器）-50；0 字节空文件一票否决 |
| **2. 路径与容器语义** | 命中经典存档目录词（`save` / `saves` / `savedata` / `slot` / `profile`）+20；命中 L1 引擎推导目录 +30；位于游戏专属 `AppData`/`Documents` 子树 +15 | 命中系统/引擎噪声黑名单目录（`ShaderCache` / `GPUCache` / `Code Cache` / `Crashpad` / `Logs` / `Temp` / `Analytics` / `DXCache`）直接否决；位于系统目录（`Windows` / `ProgramData\Microsoft`）直接否决 |
| **3. 命名与后缀特征** | 强存档后缀（`.sav` / `.save` / `.rpgsave` / `.es3` / `.sl2` / `.ksd` / `.dat`）+15；槽位模式命名（`slot01` / `auto_0` / `save_1`）+15 | 明显日志/临时/锁/崩溃/媒体资源后缀（`.log` / `.dmp` / `.tmp` / `.lock` / `.pak` / `.mp4` / `.png` 缩略图除外单独配对）扣分或否决；`.txt` 若命中 `log/debug/error/crash/trace` 直接否决 |
| **4. 内容魔数与熵值** | 文件头为 JSON / XML / SQLite / 常见压缩头 / 结构化二进制且大小处于合理存档区间（16 B – 64 MB）+10 | PE/DLL 可执行头、DXBC/SPIR-V 着色器魔数、典型视频/音频大文件头直接否决 |
| **5. 注册表专项语义** | 位于 `<hkcu>\Software\<Company>\<Product>` 下，包含进度/关卡/角色/旗标键或二进制块，且排除纯分辨率键 +30 | 仅修改 `Screenmanager Resolution` / 窗口位置 / 语言等纯显示配置键 → 标记为 `ConfigOnly`（低优先级），不误判为主进度 |

#### （3）共享容器防扩张护栏（Anti-Blast-Radius Guard）
当候选路径落入已知**多游戏共享根目录**（例如 `<winDocuments>\My Games`、`<winAppData>`、`<winLocalAppDataLow>`、`<winAppData>\Goldberg SteamEmu Saves`、`<steamUserData>\<steamId>`、`<gameRoot>` 顶层）时：
- **严禁向上聚合到共享根本身**：至少必须下沉到具体游戏专属子目录（如 `<winDocuments>\My Games\<GameName>\Saves`）。
- 若散落在共享根目录或 `<gameRoot>` 顶层且无专属子目录，自动切换为 **`explicit_files`（显式白名单文件模式）**，仅保护经观测确认的具体文件及其严格同后缀槽位通配符（如 `save_*.sav`），绝不盲目保护整个根目录。

#### （4）跨机变量化规则输出（兼容 Ludusavi YAML）

```yaml
# 产出示例：人类可读、跨机可移植、可直接导入/贡献回 Ludusavi 社区
schema_version: 2
game_id: "elden-chronicle"
source: "etw_learned"          # manifest | engine_plugin | etw_learned | user_manual
confidence: 94
variables:
  steam_id_slot: "<steamId>"   # 支持跨机/跨账号自动重映射
scopes:
  - id: "main-saves"
    kind: "file"
    root: "<winAppData>/EldenChronicle/<steamId>"
    policy: "include_globs"    # include_globs | explicit_files | whole_subtree
    include:
      - "**/*.sl2"
      - "**/*.sl2.bak"
    exclude:
      - "**/GraphicsConfig.xml"
      - "**/*.log"
    max_file_bytes: 67108864   # 64 MB 单文件熔断
  - id: "player-prefs"
    kind: "registry"
    root: "<hkcu>\\Software\\ChronicleStudio\\EldenChronicle"
    exclude_values:
      - "Screenmanager *"
```

---

## 5. 存储、快照与版本引擎（`save-vault`）

### 5.1 跨机变量体系与 `<steamId>` 重映射

| 变量占位符 | Windows 默认解析目标 | 跨机 / 跨账号迁移行为 |
| :--- | :--- | :--- |
| `<gameRoot>` | 当前机器该游戏的零拷贝引用目录 | 按目标机器重新绑定的游戏目录解析 |
| `<winAppData>` | `FOLDERID_RoamingAppData` | 自动适配目标机器用户名 |
| `<winLocalAppData>` | `FOLDERID_LocalAppData` | 自动适配目标机器用户名 |
| `<winLocalAppDataLow>` | `FOLDERID_LocalAppDataLow` | 自动适配目标机器用户名 |
| `<winDocuments>` | `FOLDERID_Documents` | 自动适配 OneDrive/自定义“文档”位置 |
| `<winPublicDocuments>` | `FOLDERID_PublicDocuments` | 适配系统盘符 |
| `<winSavedGames>` | `FOLDERID_SavedGames` | 自动适配当前用户 |
| `<winProgramData>` | `FOLDERID_ProgramData` | 适配系统盘符 |
| `<steamUserData>` | 注册表自动探测 Steam `userdata` 目录 | 自动适配目标机器 Steam 安装路径 |
| `<steamId>` | 本机当前 Steam3 ID / 模拟层配置 ID | **自动重映射**：设备 A（ID `11111`）的云档拉取到设备 B（ID `22222` 或 Goldberg 默认 ID）时透明写入目标 ID 目录 |
| `<hkcu>` | `HKEY_CURRENT_USER` | 自动落入目标机器当前登录用户注册表配置单元 |

### 5.2 SQLite (WAL) 核心 Schema 设计

元数据统一收口至 `%LOCALAPPDATA%\GameSaver\vault.db`（开启 `PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;`）：

```sql
-- 1. 游戏实体（零拷贝引用为主，彻底解耦本体托管）
CREATE TABLE games (
    game_id          TEXT PRIMARY KEY,
    display_name     TEXT NOT NULL,
    install_root     TEXT NOT NULL,            -- 原地安装目录（零拷贝引用）
    executable_rel   TEXT NOT NULL,
    platform_source  TEXT NOT NULL,            -- local | steam | epic | gog | managed_body
    platform_app_id  TEXT,                     -- 如 Steam AppID
    active_branch    TEXT NOT NULL DEFAULT 'main',
    head_snapshot_id TEXT,                     -- 当前工作区对应基线快照
    body_module_json TEXT,                     -- 可选：本体扩展模块元数据（NULL 表示未启用）
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);

-- 2. 存档保护规则（支持版本演进与自适应增量候选）
CREATE TABLE save_rules (
    rule_id          TEXT PRIMARY KEY,
    game_id          TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    status           TEXT NOT NULL,            -- active | pending_review | archived
    source           TEXT NOT NULL,            -- manifest | engine_plugin | etw_learned | manual
    confidence       INTEGER NOT NULL,
    rule_yaml        TEXT NOT NULL,            -- Ludusavi 兼容规范化 YAML
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);

-- 3. 快照 Commit DAG（类似 Git，支持多周目分支与真分叉追踪）
CREATE TABLE snapshots (
    snapshot_id      TEXT PRIMARY KEY,         -- BLAKE3(canonical_manifest) 内容寻址 ID
    game_id          TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    parent_id        TEXT REFERENCES snapshots(snapshot_id),
    second_parent_id TEXT REFERENCES snapshots(snapshot_id), -- 合并冲突时记录双亲
    branch_name      TEXT NOT NULL,            -- 如 main, ng-plus, conflict/laptop-20261220
    kind             TEXT NOT NULL,            -- exit | autosave | manual | pre_launch | pre_restore | cloud_import
    device_id        TEXT NOT NULL,
    note             TEXT,
    file_count       INTEGER NOT NULL,
    registry_count   INTEGER NOT NULL,
    logical_bytes    INTEGER NOT NULL,
    stored_bytes     INTEGER NOT NULL,         -- 压缩去重后增量体积
    manifest_blob    BLOB NOT NULL,            -- Zstd 压缩的完整文件树 + 注册表树清单
    pinned           INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL
);
CREATE INDEX idx_snapshots_game_branch ON snapshots(game_id, branch_name, created_at DESC);

-- 4. 分支指针（多周目 / 多存档槽位）
CREATE TABLE branches (
    game_id          TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    branch_name      TEXT NOT NULL,
    tip_snapshot_id  TEXT NOT NULL REFERENCES snapshots(snapshot_id),
    is_conflict      INTEGER NOT NULL DEFAULT 0,
    updated_at       INTEGER NOT NULL,
    PRIMARY KEY (game_id, branch_name)
);

-- 5. 本地 CAS 对象与 Pack 索引（支撑 GC 与增量同步）
CREATE TABLE cas_objects (
    object_hash      TEXT PRIMARY KEY,         -- 64-hex BLAKE3
    kind             TEXT NOT NULL,            -- whole_file | chunk | chunk_list | registry_tree
    raw_bytes        INTEGER NOT NULL,
    stored_bytes     INTEGER NOT NULL,
    ref_count        INTEGER NOT NULL DEFAULT 1,
    created_at       INTEGER NOT NULL
);

-- 6. 云端同步后端与远端引用状态
CREATE TABLE sync_remotes (
    remote_id        TEXT PRIMARY KEY,
    name             TEXT NOT NULL,
    driver           TEXT NOT NULL,            -- webdav | s3 | onedrive | smb | baidu
    config_encrypted BLOB NOT NULL,            -- 经 Windows DPAPI 保护的连接配置
    e2e_enabled      INTEGER NOT NULL DEFAULT 1,
    enabled          INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE sync_refs (
    remote_id        TEXT NOT NULL REFERENCES sync_remotes(remote_id) ON DELETE CASCADE,
    game_id          TEXT NOT NULL REFERENCES games(game_id) ON DELETE CASCADE,
    branch_name      TEXT NOT NULL,
    remote_tip_id    TEXT,
    last_synced_at   INTEGER,
    PRIMARY KEY (remote_id, game_id, branch_name)
);
```

### 5.3 Hybrid CAS 与注册表快照物理布局
```text
<VaultRoot>/
├── vault.db / vault.db-wal / vault.db-shm
├── objects/
│   └── ab/
│       └── ab91f3...c8.zst      # BLAKE3 前两位分桶，Zstd 压缩密文/明文对象
└── staging/                     # 原子恢复/解压临时区（崩溃重启自动清扫）
```

- **混合去重策略**：
  - **小文件（≤ 4 MB）**：单文件直接计算 BLAKE3 哈希并经 Zstd(level 3) 写入 `objects/`。绝大多数常规 `.sav` / `.json` / `.ini` 零分块开销。
  - **大单体存档（> 4 MB）**：自动启用 **FastCDC**（`min=256 KiB, avg=1 MiB, max=4 MiB`）切割为内容定义块，每一块独立 BLAKE3 去重 + Zstd 存储，并生成一个 `chunk_list` 清单对象。对 50 MB 策略游戏/模拟器记忆卡存档，单次局部改动仅新增几十至数百 KB。
- **注册表一等公民**：
  - 每次快照使用 `winreg` 遍历规则命中的 `<hkcu>` 子树，按键路径和值名字典序规范化序列化为 `RegistryTree`（严格保留 `REG_SZ / REG_EXPAND_SZ / REG_DWORD / REG_QWORD / REG_BINARY / REG_MULTI_SZ` 原始类型与字节），计算 BLAKE3 存入同一个 `objects/` 与同一个 `Snapshot` 清单。
  - 回滚/切分支时，按差异精确恢复（写回新增/修改值，删除该快照不存在的脏键，保留被 `exclude_values` 排除的本机显示分辨率键）。
- **GC 铁律（防对象悬空）**：
  - 所有剪枝（`autosave` 折叠清理、超出保留上限清理）必须**先完成 SQLite 事务提交**，再异步 Mark-and-Sweep 回收零引用物理对象；任何失败绝不删除仍在清单中被引用的块。

### 5.4 会话生命周期、热快照与原子恢复状态机

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> PreLaunchCheck: 用户启动游戏（平台内）
    Idle --> RunningWatched: Daemon 检测到桌面/Steam 直接启动游戏

    PreLaunchCheck --> ConflictPrompt: 云端存在未解决分叉分支
    ConflictPrompt --> PreLaunchCheck: 用户选定分支并完成工作区切换
    ConflictPrompt --> Idle: 用户取消启动

    PreLaunchCheck --> DirtyProtect: 本地磁盘相对 head_snapshot 有未提交改动
    DirtyProtect --> RunningWatched: 自动落 pre_launch 快照后普通权限拉起游戏
    PreLaunchCheck --> RunningWatched: 本地干净 → 普通权限拉起游戏

    state RunningWatched {
        [*] --> Monitoring
        Monitoring --> DebounceWait: ETW 捕获受保护文件写闭事件
        DebounceWait --> HotSnapshot: 静默 5s 且无独占锁
        DebounceWait --> Monitoring: 继续有新写入（重置计时器）
        HotSnapshot --> Monitoring: 写入轻量 autosave 快照（不阻断游戏）
    }

    RunningWatched --> ExitDrain: Daemon 确认进程树全退
    ExitDrain --> CommitExit: Restart Manager 校验无残余文件锁（瞬态锁退避重试）
    CommitExit --> SyncPush: 内容有变化 → 写 exit 快照 + 折叠多余 autosave
    CommitExit --> Idle: 内容无变化
    SyncPush --> Idle: 后台 Packfile 增量推送（遇分叉自动留分支不覆写）
```

- **恢复与切分支的原子性保证**：
  1. 强制校验目标游戏进程树未运行。
  2. 先将当前磁盘 + 注册表拍一份 `pre_restore` 快照落库（保证“撤销恢复”永远可行）。
  3. 将目标快照的所有文件解压校验 BLAKE3 到同盘符 `staging/<op_id>/`，确认全部完整无损后再批量替换工作区与注册表。
  4. 中途若遇文件锁或 IO 失败，立即从 `pre_restore` 回滚工作区，避免半新半旧的混合坏档。

---

## 6. 云同步、多后端与 Git 式冲突引擎（`sync-engine`）

### 6.1 统一多后端抽象与 Packfile 增量协议
为同时兼顾 **S3 / WebDAV / NAS 的通用标准** 与 **百度网盘的高频小请求限速/内容风控特性**，同步层采用 **OpenDAL + Packfile 批打包 + 可选客户端 E2E 加密**：

```rust
#[async_trait]
pub trait RemoteStorage: Send + Sync {
    async fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, SyncError>;
    async fn read(&self, path: &str) -> Result<Bytes, SyncError>;
    async fn read_range(&self, path: &str, offset: u64, len: u64) -> Result<Bytes, SyncError>;
    async fn write(&self, path: &str, data: Bytes) -> Result<(), SyncError>;
    async fn delete(&self, path: &str) -> Result<(), SyncError>;
}
```
- **标准后端**：直接由 `opendal::Operator` 一套实现覆盖 WebDAV（坚果云 / Alist / 群晖 / Nextcloud）、S3 / Cloudflare R2 / Aliyun OSS / B2、OneDrive、SMB、本地目录。
- **百度网盘适配器**：实现同一 `RemoteStorage` Trait（内部封装 OAuth2 刷新、分片预上传/超秒传与限速退避）。
- **Packfile 远端布局**（借鉴 Git Pack / Restic Pack）：
  ```text
  <RemoteRoot>/gamesaver-v2/
  ├── repo.json                          # 仓库版本、加密盐值与加密主密钥信封
  ├── games/<game_id>/
  │   ├── packs/<pack_hash>.gsp          # 将单次推送的所有缺块合并打包（上限 16 MB/包）
  │   ├── packs/<pack_hash>.idx          # 包内 object_hash -> (offset, len) 索引
  │   ├── manifests/<snapshot_id>.gsm    # 单个提交的元数据与文件/注册表树清单
  │   └── refs/
  │       └── <branch_slug>__<device_id>.ref  # 按设备隔离写入，彻底避免多机并发覆盖同一 ref 文件！
  ```
  > **关键设计点**：远端 `refs/` 采用**按 `(branch, device_id)` 独立落文件**（无锁并发安全），不再要求网盘支持原子 CAS 写（百度网盘与多数 WebDAV 不支持 `If-Match` 原子锁）。任一客户端拉取时读取该游戏 `refs/` 下所有设备的最新指针即可重建完整 Commit DAG。

### 6.2 可选客户端端到端加密（E2E Encryption）
- 用户设置一份同步口令（支持恢复密钥导出），本地经 **Argon2id** 派生 KEK（Key Encryption Key），用于封装随机生成的 256-bit 仓库主密钥（Master Key）并写入 `repo.json`；本机主密钥托管在 Windows DPAPI / Credential Manager 中免重复输入。
- 每个 Packfile 与 Manifest 在离开本机前采用 **ChaCha20-Poly1305 AEAD** 加密（附带路径与哈希作为 AAD 防替换篡改），文件扩展名与内容对外完全不可读——从根源杜绝网盘敏感词/版权误杀与隐私泄露。

### 6.3 Git 式 Commit DAG 冲突判定与解决流程
不依赖设备本地时间戳，严格通过快照血缘图（`parent_id` 祖先可达性）判定同步关系：

| 拓扑关系 | 判定条件 | 自动行为 |
| :--- | :--- | :--- |
| **Up-to-Date** | `local_tip == remote_tip` | 无需操作 |
| **Ahead（本地领先）** | `remote_tip` 是 `local_tip` 的祖先 | 仅打包上传缺失的 CAS 对象到新 Packfile + 上传 Manifest + 更新本机 ref |
| **Behind（云端领先）** | `local_tip` 是 `remote_tip` 的祖先 | 按需下载缺失块（支持 `read_range` 或整 Pack 拉取）+ 校验 BLAKE3 → 若本地无未提交脏改，可一键或自动快进更新工作区 |
| **Diverged（真分叉冲突）** | 互不为祖先（设备 A 与设备 B 离线各自推进） | **永不静默覆写**：1) 后台拉取对方快照并保留为独立分支 `conflict/<other_device>-<date>`；2) 下次启动前弹出双分支对比卡（展示设备名、游玩时长、变化文件数、时间）；3) 玩家选定一条线继续游玩，另一条线永久保留在分支列表中随时可切回 |

---

## 7. 彻底解耦的可选扩展：游戏本体打包与云游戏库（`body-archive-ext`）

游戏本体管理降级为独立可选插件，**零拷贝存档守护完全不依赖它**：
- **触发条件**：仅当用户明确对某款便携解压游戏点击“归档本体到云端”时生效。
- **与存档引擎的唯一协作契约**：打包时直接调用 `rule-engine` 查询该游戏的生效排除清单，自动剔除所有 `<gameRoot>` 内受保护的存档文件与日志缓存，确保云端本体包纯净且不包含个人进度。
- **复用基础设施**：复用 `sync-engine` 的 `RemoteStorage`（OpenDAL + 百度适配器）与可选 E2E 加密流，支持分卷上传、断点续传与新机器一键安装还原后自动衔接 `save-vault` 恢复最新存档。

---

## 8. 数据安全不变量与验证策略

### 8.1 七条不可违背的工程不变量（Invariants）
1. **权限最小化不变量**：`gamesaver-daemon` 永不执行任何面向用户目录或注册表的写操作；游戏进程永不继承管理员令牌。
2. **先保护后覆盖不变量**：任何会改写磁盘存档或注册表的操作（恢复历史、切换分支、云端拉取覆写），必须先完成 `pre_restore` 快照提交。
3. **落盘先于回收不变量**：CAS 物理对象 GC 必须严格发生在 SQLite 剪枝事务 `COMMIT` 之后。
4. **内容寻址完整性不变量**：写入工作区的每一个文件块必须通过 BLAKE3 校验，校验失败立即中止并回滚，绝不写出半截坏档。
5. **共享根防爆破不变量**：L2/L3 自动学习绝不允许生成以共享父目录（`My Games` / `AppData` / `<gameRoot>`）为全目录递归保护根的规则。
6. **分叉零静默覆写不变量**：后台自动同步检测到 DAG 分叉时必须保留双分支，严禁按时间戳覆盖较旧提交。
7. **规则可解释可迁移不变量**：任何生效规则都能导出为纯文本 Ludusavi 兼容 YAML，用户随时可脱离本平台独立恢复数据。

### 8.2 分层测试验证体系
- **L3 行为打分回放测试（Deterministic Replay）**：录制真实游戏的 ETW 原始事件流（含 Unity、UE、Electron、RPGM、Galgame、带大量着色器噪声与多进程转交的样本）存为脱敏 fixture，CI 中毫秒级回放断言打分与防扩张护栏不退化。
- **SQLite + Hybrid CAS 故障注入测试**：模拟恢复中途文件锁死、大存档 FastCDC 局部修改去重率验证、注册表类型保真度测试、剪枝与 GC 断电恢复测试。
- **多端并发冲突与同步测试**：基于内存 Mock OpenDAL + Mock 百度网盘服务端，模拟双机离线分叉、Packfile 断点重传、E2E 密钥错误拦截、跨 `<steamId>` 重映射恢复。
- **Windows Service 实机契约测试**：验证 Named Pipe SDDL 拒绝跨用户接入、普通用户拖放与启动权限完整性、脱离平台直接启动游戏进程树的端到端捕获。

---

## 9. 分阶段演进与实施路线图

| 阶段 | 核心交付 | 里程碑验收标准 |
| :--- | :--- | :--- |
| **Phase 1：无头核心引擎（Core & Vault）** | `rule-engine`（L0 Ludusavi Manifest + L1 声明式引擎插件）+ `save-vault`（SQLite WAL + Hybrid CAS + 注册表快照 + 多分支原子恢复） | CLI 可零拷贝扫描本机 Steam/本地游戏，1 秒命中已知游戏规则，完成文件 + 注册表快照、多分支切换与原子回滚 |
| **Phase 2：内核遥测与智能学习（Daemon & ETW）** | `etw-sensor` + `gamesaver-daemon`（Windows Service + ACL Named Pipe）+ L3 纯确定性行为打分 + 游戏中无锁热快照 | 普通权限客户端实现脱离平台自动感知游戏起止；未知游戏首次游玩后自动剥离启动噪音并产出 Ludusavi 兼容规则；运行中 5s 防抖热备生效 |
| **Phase 3：多云同步与冲突治理（Sync & E2E）** | `sync-engine`（OpenDAL + 百度适配器 + Packfile 增量 + E2E 加密 + DAG 分叉冲突 + `<steamId>` 重映射） | 跨两台测试机/双目录完成块级增量同步、加密落盘验证、离线双机分叉保留双分支与一键抉择 |
| **Phase 4：桌面客户端与可选本体扩展（App & Ext）** | 普通权限 Tauri 2 + Vue 3 + Pinia + Tailwind v4 + Reka UI 桌面端（多周目时间线/分支 Diff/实时守护/零阻断规则确认卡/Git 冲突对比卡）+ NSIS 服务安装器 + `body-archive-ext` 可选本体模块 | 完整安装包一次注册 Service，零 UAC 弹窗日常使用；可选开启便携游戏本体打包上云 |

### 9.1 配套子系统接口规格文档
- [Phase 1 规格：rule-engine & save-vault](./specs/phase1-rule-and-vault-spec.md)
- [Phase 2 规格：ipc-proto、etw-sensor、daemon、L3 打分与 session-runtime](./specs/phase2-daemon-etw-scoring-spec.md)
- [Phase 3 规格：sync-engine（多后端、Packfile、E2E 加密与 DAG 冲突）](./specs/phase3-sync-packfile-crypto-spec.md)
- [Phase 4 规格：桌面前端架构、交互原型与前后端 IPC 契约](./specs/phase4-frontend-ui-spec.md)
