# GameSaver v2 (Clean-Slate Rebuild)

本分支（`v2`）用于 **GameSaver 下一代存档识别与管理平台** 的全新架构重建。

## 分支与版本管理约定

- `v2`（当前分支）：全新重建主开发分支，按 Cargo Workspace 模块化推进。
- `main`：冻结在稳定的 **v1.0.48**（`12ec7f0`，887 条测试全绿），重建期间作为日常稳定保底版本；待 `v2` 完整验收后再合回 `main`。
- `archive/v1` 与标签 `v1.0.48-archive`：v1 最终基线的永久远端归档锚点，随时可通过 `git show archive/v1:<path>` 查阅历史实现或定点提取复用组件（如百度网盘底层协议与视觉样式）。

## 架构设计基线与子系统规格

- 总体架构基线：[docs/next-gen-save-architecture.md](docs/next-gen-save-architecture.md)
- Phase 1 规格（`rule-engine` & `save-vault`）：[docs/specs/phase1-rule-and-vault-spec.md](docs/specs/phase1-rule-and-vault-spec.md)
- Phase 2 规格（`ipc-proto`、`etw-sensor`、`daemon`、L3 打分与 `session-runtime`）：[docs/specs/phase2-daemon-etw-scoring-spec.md](docs/specs/phase2-daemon-etw-scoring-spec.md)
- Phase 3 规格（`sync-engine` 多后端、Packfile、E2E 加密与 DAG 冲突）：[docs/specs/phase3-sync-packfile-crypto-spec.md](docs/specs/phase3-sync-packfile-crypto-spec.md)
- Phase 4 规格（Vue 3 + Pinia + Tailwind v4 + Reka UI 前端架构、原型与 IPC 契约）：[docs/specs/phase4-frontend-ui-spec.md](docs/specs/phase4-frontend-ui-spec.md)

- **权限模型**：三段式 C/S 权限分离（只读遥测 Windows Service + ACL Named Pipe + 普通权限桌面端/代理）
- **识别引擎**：L0 Ludusavi 知识库 → L1 声明式 YAML 引擎插件 → L2 纯内存三合一实时 ETW（Process / File / Registry）→ L3 纯确定性多维行为打分
- **存储引擎**：SQLite (WAL) 元数据 + 混合 CAS（BLAKE3 + FastCDC + Zstd）+ 注册表一等公民快照 + 原生 Git 式多周目分支
- **同步引擎**：Apache OpenDAL 多云后端 + 百度网盘适配器 + Packfile 块级增量 + 可选客户端端到端加密 + Commit DAG 冲突分支模型
- **产品边界**：默认零拷贝引用原游戏路径，便携游戏本体打包与云游戏库作为独立可选扩展模块
