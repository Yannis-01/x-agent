# 记忆管理第二阶段五组件（单一 memory_management crate）

## 背景

记忆管理域第一阶段已经交付检索契约、FTS5 索引、公共统计与工作目录记忆四个插件。本阶段按《详细设计-内核-上下文-记忆管理.md》《详细设计-内核-上下文-记忆管理-记忆类型.md》《详细设计-内核-上下文-记忆管理-记忆治理与生成.md》在单一 `memory_management` 逻辑插件下交付剩余 13 个功能组件中的 5 个（`memory_global`/`memory_rules`/`memory_agents`/`memory_experience`/`memory_migration` 子模块）：

1. `memory-global`：用户级 AGENTS.md / rules 发现、`agents_md` 系统提示词段落、Managed 保护语义。
2. `memory-rules`：`.cac/rules/*.md` 发现、frontmatter `paths`/`globs` 条件规则匹配与按需注入、persistent 层排除入参协同。
3. `memory-agents`：三作用域 agent 记忆路径解析与归属判定、上下文提示词章节、子代理工具/首轮提示词注入、user 作用域快照三态与初始化、teammate 继承辅助。
4. `memory-experience`：`_experienceIndex.json` / `lexical-v1.json`、V1/V2 两阶段检索、预处理、BM25F、拒答门槛、强信号、同义词、错误签名、衰减与 token 预算、反馈检测与降级计数、索引自愈/重建/回填、预取门控与 `relevant_experiences` 附件、`REFINE_INSTRUCTIONS` 常量。
5. `memory-migration`：ContextFS → legacy 批量回迁、类型反向映射、描述生成、`MEMORY.md` 索引去重追加、幂等标记、dry-run，并订阅首次召回事件。

本阶段不实现第三阶段四个组件（`memory-eliminate`、`memory-auto-workspace`、`memory-auto-experience`、`memory-dream`），但通过契约、事件、常量与服务槽为它们保留设计接缝。

## 目标

- 在 `crates/core/contracts/context-management-contracts/src/memory/` 扩展五组件所需数据模型、事件、统一错误语义和服务槽；保持第一阶段公开类型和行为兼容。
- 在既有单一 `crates/core/plugins/context-management/memory-management` crate（package `codeagent-plugin-memory-management`，`plugin_id = "memory_management"`，`logical_plugins = ["memory_management"]`）内新增 `memory_global`/`memory_rules`/`memory_agents`/`memory_experience`/`memory_migration` 五个子模块，共享顶层 `src/plugin.rs`/`src/plugin/factory.rs` 适配入口、`tests/` 布局、`environment-management-contracts` 环境变量声明、`configuration-and-feature-flags-contracts` 配置读取、Cordis `ServiceRef::call` 调用约定与插件边界。
- `contracts/core-plugins.json` 保持单一 `memory_management` 条目（不新增五个/13 个 plugin_id），重新生成 `core-plugin-catalog`；Cargo workspace 保持单一 `memory-management` member，`bootstrap-runtime` 从 `codeagent_plugin_memory_management` 引入五组件，接入默认装配与 `bootstrap-plan` 声明顺序（无晚发布重启）。
- 对第一阶段 `memory_workspace` 子模块做最小协同扩展：召回入参 `exclude_types`、条件规则按需注入与序列化器注册，保持既有测试全部通过。
- 按真实外部能力缺口记录 `TODO(memory-phase2-external: ...)`，不留范围内 TODO。

## 非目标

- 不修改其他业务域插件（含 `agent-team`、`subagent`、`agent-runtime`、工具域）。
- 不恢复旧 `memory-management` / `MemoryService` / `MemoryRetrieval` / `memory_ranker` / WASI 记忆排序链路。
- 不创建 PR、不 squash；不实现第三阶段四个插件。
- 不修改外部 `CodeAgentContracts` 仓库或 Cordis 框架。

## 验收

- `openspec validate memory-phase2-quick --strict` 通过。
- 单一 crate 内五个新子模块的单元/集成/插件生命周期/契约测试通过；第一阶段四个子模块回归通过。
- 契约事件、索引双格式、V1/V2 分发、反馈降级、迁移幂等、路径遍历防护、快照三态、条件规则 globs 均有测试覆盖。
- `cargo fmt --all -- --check`、受影响 `cargo check`/`clippy`、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`python -B scripts/generate_core_plugin_catalog.py --check` 通过。
