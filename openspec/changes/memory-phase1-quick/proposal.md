# 记忆管理第一阶段四组件（单一 memory_management crate）

## 背景

记忆管理域的目标态由单一 `memory_management` 逻辑插件下的 13 个功能组件组成。当前仓库已删除作废的旧 SQLite 记忆链路，并交付新的检索契约、FTS5 检索实现、公共召回统计与工作目录记忆能力。本阶段在单一 `memory-management` crate（package `codeagent-plugin-memory-management`，logical plugin `memory_management`）内交付前四个子模块/组件，并提供可独立验证、可被后续九个组件消费的契约与服务槽：

1. `memory-index`：检索契约与实现注册（零业务依赖）。
2. `memory-index-fts5`：FTS5 索引、检索、增量对账与事件同步。
3. `memory-stats`：`_recallStats.json` 公共使用记录。
4. `memory-workspace`：工作目录发现、扫描、提示词组装、每轮召回预取注入、模型写入门控与 HTTP 文件管理端点。

## 目标

- 在 `crates/core/contracts/context-management-contracts` 新增本地 `memory` 契约模块，落地主设计 3.1.6.5/3.1.6.6 的数据类型、事件语义、服务槽与统一 `MemoryError` fail-soft 语义。
- 在单一 `crates/core/plugins/context-management/memory-management` crate（package `codeagent-plugin-memory-management`，`plugin_id = "memory_management"`，`logical_plugins = ["memory_management"]`）内新增 `memory_index`/`memory_index_fts5`/`memory_stats`/`memory_workspace` 四个子模块，共享顶层 `src/plugin.rs` 适配入口、`tests/` 测试布局、环境变量声明、配置/特性开关契约与插件依赖边界。
- 完成 7 阶段发现、扫描、MEMORY.md 双层截断与校验、提示词组装、写入白名单、每轮非阻塞召回预取与附件注入、GET/DELETE `/api/v2/memory/files`。
- 在 `contracts/core-plugins.json` 仅保留单一 `memory_management` 条目（不登记四个/13 个 plugin_id），生成目录、Cargo workspace（单一 member）与 bootstrap 默认装配从 `codeagent_plugin_memory_management` 引入四组件；旧记忆链路引用在基线清理分支已删除，本阶段保持无悬空引用。

## 非目标

- 不实现其余九个组件：global、rules、agents、experience、migration、eliminate、auto-workspace、auto-experience、dream。
- 不修改外部 `CodeAgentContracts` 仓库。
- 不创建 PR、不做 squash。
- 旧 `memory-management` crate、旧 `MemoryService`/`MemoryRetrieval`/`SqliteMemoryPlugin`/`MemoryCandidate`/`memory_ranker`/WASI/Worker 记忆排序链路全部移除，不保留兼容层。

## 验收

- `openspec validate memory-phase1-quick --strict` 通过。
- 单一 crate 的 `tests/` 覆盖契约、FTS5 三层过滤与对账/重建、统计缓冲与锁、工作目录发现/截断/召回/`HTTP` 端点。
- `cargo fmt --all -- --check`、`cargo check --workspace --all-targets --locked`、受影响 clippy、三个 Python 门禁通过。
