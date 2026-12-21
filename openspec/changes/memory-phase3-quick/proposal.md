# 记忆管理第三阶段四插件

## 背景

记忆管理域第一阶段已交付检索契约、FTS5 索引、公共统计与工作目录记忆四个组件；第二阶段已交付全局、规则、agent、经验与迁移五个组件。本阶段按《详细设计-内核-上下文-记忆管理.md》《详细设计-内核-上下文-记忆管理-记忆类型.md》《详细设计-内核-上下文-记忆管理-记忆治理与生成.md》在单一 `memory_management` 逻辑插件下交付 13 个功能组件中最后 4 个（`memory_eliminate`/`memory_auto_workspace`/`memory_auto_experience`/`memory_dream` 子模块）：

1. `memory-eliminate`：目录计数自查与超阈值后台淘汰、三级分层淘汰、提取前同步限额 `enforce_memory_limit`、`memory-management/memory.delete` 事件、`autoMemoryEviction` 配置与淘汰遥测。
2. `memory-auto-workspace`：AutoMemoryGate 六步决策（15 项 reason）、10 条持久信号正则（9 组语义类）、eligible-delta 三类过滤、covered-range 防重与游标校准、主 agent 已写互斥、固定 N 轮门控、熔断冷却闭环、工具白名单投影、idle timeout、fork 提取工作目录记忆、`memory-management/memory.write` 事件、session memory 第二通道（`memory` prompt 段落、首轮注入、10 章节模板、更新提示、空模板检测、compact 截断、会话笔记读写）、`session.closed` 排空与多会话隔离。
3. `memory-auto-experience`：轮次结束独立触发经验提取（与 auto-workspace 同事件点、互不影响）、per-session coalescing 状态机与尾部运行上限、三步提示词、fork 提取、写入路径发现、索引重建与 `MEMORY.md` 悬空指针清理、`memory-management/memory.write` 事件、`experience_saved` 系统消息、`session.closed` 排空与失败隔离。
4. `memory-dream`：总门控与调用方守卫、cheapest-first 调度门控（时间→会话→锁）、跨进程整理锁竞争与回收、5 阶段整理提示词（Phase 5 编译期复用 `REFINE_INSTRUCTIONS`）、DreamTask 后台任务与 SSE/遥测事件、整理活动报告（前后索引快照 + `.archived/` 解析 + `memory-stats` 统计）、整理落盘后 `memory-management/memory.write` 与索引/指针维护。

## 目标

- 在 `crates/core/contracts/context-management-contracts/src/memory/` 扩展第三阶段公开数据模型、事件与服务槽，保持 phase1/2 类型、事件、方法签名兼容；将 `REFINE_INSTRUCTIONS` 提升为契约共享常量并由 `memory-experience` 重新导出，实现 dream 的编译期复用且不引入运行时插件依赖。
- 在既有单一 `crates/core/plugins/context-management/memory-management` crate（package `codeagent-plugin-memory-management`，`plugin_id = "memory_management"`，`logical_plugins = ["memory_management"]`）内新增 `memory_eliminate`/`memory_auto_workspace`/`memory_auto_experience`/`memory_dream` 四个子模块，共享顶层 `src/plugin.rs`/`src/plugin/factory.rs` 适配入口、`tests/` 布局、`environment-management-contracts` 环境变量声明、`configuration-and-feature-flags-contracts` 配置读取、Cordis `ServiceRef::call` 调用约定与插件边界。
- `contracts/core-plugins.json` 保持单一 `memory_management` 条目（不登记四个/13 个 plugin_id），重新生成 `core-plugin-catalog`；Cargo workspace 保持单一 `memory-management` member，`bootstrap-runtime` 从 `codeagent_plugin_memory_management` 引入四组件接入默认装配与 `bootstrap-plan` 依赖顺序（无晚发布重启），更新 `docs/plugin-boundaries.md` 单一插件说明。
- 为 phase1/2 组件提供必要接缝：`memory-auto-workspace` 消费 `MemoryEliminateService` 与 `MemoryStatsService`，注册 `memory` prompt section，经验提取使用 `MemoryExperienceService` 可选重建接缝，dream 只做契约常量编译期复用。
- 按真实外部能力缺口记录 `TODO(memory-external: ...)`，不留范围内 TODO；对现有 subagent 未提供的 fork 参数/工具 schema 投影/权限回调提供可注入端口与可运行降级。

## 非目标

- 不修改其他业务域插件（含 `agent-runtime`、`subagent`、`agent-team`、工具域）。
- 不恢复旧 `memory-management` / `MemoryService` / `MemoryRetrieval` / `memory_ranker` 等已删除实现。
- 不修改外部 `CodeAgentContracts` 仓库或 Cordis 框架；契约扩展只放本地 `context-management-contracts::memory`。
- 不创建 PR、不 squash；不实现设计明确标注“待定时后台服务另行设计”的进程启动 dream 调度服务。

## 验收

- `openspec validate memory-phase3-quick --strict` 通过。
- 单一 crate 内四个新子模块的单元/集成/插件生命周期/契约测试通过；phase1/2 九个子模块回归通过。
- 六步门控 15 项 reason、10 条持久信号、eligible-delta/covered-range、熔断冷却、工具投影、idle timeout、session memory 模板与截断、经验 coalescing/trailing 上限、失败隔离、三级淘汰与 sync enforce、锁竞争/回收、5 阶段提示词、活动报告追加落盘均有测试覆盖。
- `cargo fmt --all -- --check`、受影响 `cargo test`、`cargo check --workspace --all-targets --locked`、受影响 clippy、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`python -B scripts/generate_core_plugin_catalog.py --check` 通过。
