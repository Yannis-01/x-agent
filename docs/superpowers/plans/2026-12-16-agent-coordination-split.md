# agent_coordination 拆分实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 按 v2.1 设计把 `agent_coordination` 拆成 `subagent` + `agent_team` 两个 L2 插件（含两份契约 crate 与一个公共适配器 crate），行为等价、模型可见面按设计 §4.4 映射表变化，全量验证绿。

**Architecture:** 先立三份新契约/适配器 crate（不依赖 catalog），再建两个插件 crate（从旧 crate 按设计 §4.5 映射表迁移模块），随后把 bootstrap 与三个消费方切到新 crate，最后删旧 crate、收门禁与文档。两插件之间零生产依赖、零运行时调用。

**Tech Stack:** Rust 2024（edition = "2024"）、Cordis 插件（`cordis-plugin-sdk`）、既有契约 crate、`axum`/`tokio`/`serde`。

**Spec:** [docs/superpowers/specs/2026-12-16-agent-coordination-split-design.md](../specs/2026-12-16-agent-coordination-split-design.md)（v2.1）。**文件级归属、命名、工具面、错误变体清单、测试映射全部以 spec 为准**（§4.1–§4.8、§6、§8）；本计划只锁任务顺序、每步动作与验证命令。

## Global Constraints

- 模型可见面：7 条 REST 路径/DTO/`team.*` 事件/三个环境变量名不变；工具错误码集合不变（`feature_disabled` 保留变体但工具不再发射）；工具面按 spec §4.4（flag 开 6 个 / 关 2 个）。
- 命名：plugin_id `subagent` / `agent_team`；包 `codeagent-plugin-subagent` / `codeagent-plugin-agent-team`；契约 `subagent-contracts` / `agent-team-contracts`；槽 `SubagentService`（`codeagent.agent.subagent`）/ `AgentTeamService`（`codeagent.agent.team`）；日志 target `codeagent_agent_subagent` / `codeagent_agent_team`。
- 依赖方向：`agent-team-contracts` → `subagent-contracts`；`agent-task-jobs-adapter` → `subagent-contracts` + `task-jobs-contracts`；插件 → 各自契约 + 适配器；插件之间零依赖。
- 测试布局：`tests/` + `tests/unit/`（按源模块相对路径），`src/` 无内联测试（`check_test_layout.py`）。
- 每个任务结束时对应的 `cargo check/test` 必须绿才进入下一任务。**本 worktree 会话不自动 git commit**：统一由用户经底部验收条决定提交（提交信息在最终交付时给出）。

## Review Focus（spec 隐含、需要测试钉住的输入类）

1. 旧式 `Agent` 调用带 `team_name`/`member_name` → schema 校验显式拒绝（`deny_unknown_fields`）——Task 6 的 tools 测试钉。
2. flag 关闭的宿主：工具目录只有 `Agent` + `SendMessage`；5 条团队 REST 仍注册（现状口径：REST 不受开关门控）——Task 6/7 钉。
3. 装配隔离：不挂 `agent_team` 时 `Agent`/`SendMessage` 正常注册与派发、团队工具与 REST 不存在——Task 7 钉。
4. C-3 定义工具策略：白名单只自动补 `Agent`，`deny: ["Agent"]` 不隐含 `Teammate`——Task 5 钉（沿用既有 `tools_for` 单测）。
5. 消费方调用形状不变：`hook-management` 的 `lease_visible::<SubagentService>` + `s.subagent.dispatch(..)`——Task 8 钉（编译 + 既有测试）。

---

### Task 1: `subagent-contracts` crate

**Files:**
- Create: `crates/core/contracts/subagent-contracts/**`（从 `agent-coordination-contracts` 复制后裁剪）
- Modify: 根 `Cargo.toml`（members + workspace.dependencies 增 `subagent-contracts`）

**Interfaces（后续任务依赖）:**
- Produces: `subagent_contracts::{CallerContext, BoxFuture, SubagentError, SubagentService, SubagentMetadataService, SubagentWorkspacePort, DisabledWorkspace, WorkspaceLease, WorkspaceRelease}`；`subagent_contracts::subagent::{Subagent, SubagentMetadataStore, SubagentMetadata, DispatchInput, DispatchResult, …}`；`subagent_contracts::ports::{TaskRuntimePort, TaskRegistration, TaskHandle, TaskId, …, ToolCallRef}`；`SubagentService::NAME = "codeagent.agent.subagent"`。

- [ ] 复制 `agent-coordination-contracts` → `subagent-contracts`；删除 `team/`、`approval.rs` 及对应测试
- [ ] `Cargo.toml` 改名；根 `Cargo.toml` 挂 members + workspace.dependencies
- [ ] `error.rs`：枚举改名 `SubagentError`，按 spec §4.2 删 team 专属变体（12+7 保留，`code()` 同码）
- [ ] `services.rs`：`SubagentService { pub subagent }`，NAME 换 `codeagent.agent.subagent`
- [ ] `CallerContext`/`BoxFuture` 提升到 crate 根（spec §4.2 根模块），`subagent::` 内改引用
- [ ] `lib.rs` 重写导出；`ports.rs`/`workspace.rs` 原样
- [ ] 测试：ports/errors/subagent_api/subagent_types 保留，service_slot 重写为 `SubagentService` 两槽
- [ ] 验证：`cargo test -p subagent-contracts`（预期全绿）

### Task 2: `agent-team-contracts` crate

**Files:**
- Create: `crates/core/contracts/agent-team-contracts/**`
- Modify: 根 `Cargo.toml`

**Interfaces:**
- Consumes: `subagent_contracts::{CallerContext, BoxFuture}`、`subagent_contracts::ports::TaskId` 等。
- Produces: `agent_team_contracts::{AgentTeamError, AgentTeamService, team::{AgentTeam, CreateMemberRequest, TeamManifest, …}, team::events::*}`、`approval` 模块、`AgentTeamService::NAME = "codeagent.agent.team"`。

- [ ] 复制旧契约 → `agent-team-contracts`；删除 `subagent/`、`ports.rs`、`workspace.rs` 及对应测试
- [ ] `Cargo.toml`：改名 + 依赖 `subagent-contracts`
- [ ] `error.rs`：`AgentTeamError`（12+7+`FeatureDisabled`，spec §4.2）
- [ ] `services.rs`：`AgentTeamService { pub team }`
- [ ] `team/{mod,api,type,events}.rs`、`approval.rs`：改 import（`subagent_contracts::` 根路径）、错误类型换名
- [ ] 测试：team_api/team_types/team_events/approval/errors 保留改 import，service_slot 重写，新增 `tests/contract.rs`（SSOT 五件套）
- [ ] 验证：`cargo test -p agent-team-contracts`

### Task 3: `agent-task-jobs-adapter`（公共 crate）

**Files:**
- Create: `crates/common/task-jobs-adapter/**`（`src/lib.rs` = 现 `agent-coordination/src/ports/task_jobs.rs` 全文 + import 改指新契约；单测 = `tests/unit/ports/task_jobs/tests.rs` 迁入）
- Modify: 根 `Cargo.toml`（members；不入 workspace.dependencies，path 依赖）

**Interfaces:**
- Consumes: `subagent_contracts::ports::*`、`task_jobs_contracts::*`。
- Produces: `agent_task_jobs_adapter::TaskJobsRuntime`（`impl TaskRuntimePort`，无状态可克隆）。

- [ ] 迁移文件与测试，改 import；`cargo test -p agent-task-jobs-adapter` 全绿

### Task 4: catalog 与门禁基线（插件 crate 的前置）

**Files:**
- Modify: `contracts/core-plugins.json`（删 `agent_coordination`，增 `subagent`、`agent_team` 两条 mvp）、`scripts/check_ssot_layout.py`（baseline 30→29 + `AGENT_COORDINATION_SPLIT_DESIGN_ADDITIONS={"subagent","agent_team"}`）

**Interfaces:**
- Produces: 重新生成的 `core-plugin-catalog` 里 `find("subagent")` / `find("agent_team")` 可用。

- [ ] 改 JSON + 跑 `python -B scripts/generate_core_plugin_catalog.py`；SSOT 脚本改基线（此时布局门禁因插件目录未建而红，属预期，Task 5/6 后转绿）

### Task 5: `subagent` 插件 crate

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/subagent/**`（按 spec §4.5 subagent 表迁移：`subagent/**`、`ports/{mod,session_worktree}`、`tools/{mod,agent_tool,message_tool}`、`http/{mod,recovery}`、`admission/config/context/error/descriptor/env_access/lib/plugin/**`）

**Interfaces:**
- Consumes: Task 1/3 全部产物；`core_plugin_catalog::find("subagent")`。
- Produces: `codeagent_plugin_subagent::{PLUGIN_ID, DESCRIPTOR, Factory, Activation, SubagentConfig, GateSettings}`；`Agent` 工具（纯派发）+ `SendMessage` 工具（恒注册）；2 条恢复 REST；`admission::owns`/`identity_conflict`。

- [ ] 逐模块迁移 + 符号替换（`agent_coordination_contracts`→`subagent_contracts`、`AgentCoordinationError`→`SubagentError`、`crate::team::lock`→本 crate `lock`、LOG_TARGET 换）
- [ ] `agent_tool` 删团队分支与 `team_enabled`；`message_tool` 收窄为子代理路径（去 `team_name`/`sender`）恒注册
- [ ] `inject` 去 `FeatureFlagSdk`；config 换 `SubagentConfig`；`env_access` 只留 3 个门控变量
- [ ] `tools_for` 保持 `Agent` 单名（C-3 不变）；`admission::owns` 收窄为 subagent 来源
- [ ] 迁移测试：contract/subagent/subagent_lifecycle/tools(派发分支)/http(恢复)/unit + support 所需副本
- [ ] 验证：`cargo check -p codeagent-plugin-subagent` → `cargo test -p codeagent-plugin-subagent`

### Task 6: `agent_team` 插件 crate

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-team/**`（按 spec §4.5 team 表：`team/**`、`tools/{mod,team_tools,teammate_tool,team_message_tool}`、`http/{mod,team}`、`plugin/public_events`、`admission/config/context/error/descriptor/env_access/util/lib/plugin/**`）

**Interfaces:**
- Consumes: Task 2/3 产物、`subagent_contracts::{CallerContext, BoxFuture, ports::*}`（dev-dep 真实 subagent 插件做跨插件用例）。
- Produces: `codeagent_plugin_agent_team::{PLUGIN_ID, DESCRIPTOR, Factory, Activation, AgentTeamConfig}`；`TeamCreate`/`Teammate`/`TeamMessage`/`TeamDelete`（开关门控）；5 条团队 REST；附件静态段与 Mapper；`admission::owns`（team 来源）。

- [ ] 迁移 team/** 与符号替换；`lifecycle` 的 `permission_mode`/`truncate_tail`/`WAKEUP_SUMMARY_MAX_CHARS` 落到 `util`（等价单测钉）
- [ ] `teammate_tool`（原 `Agent` 团队分支：`member_name`+`prompt`→`CreateMemberRequest`，`Parallel`）、`team_message_tool`（原 `SendMessage` 团队路径，`Exclusive`）
- [ ] 测试：plugin/contract/team_*(8)/tools/http + unit/team + support；跨插件用例 dev-dep 挂真实 subagent 插件
- [ ] 验证：`cargo check -p codeagent-plugin-agent-team` → `cargo test -p codeagent-plugin-agent-team`

### Task 7: bootstrap 迁移

**Files:**
- Modify: `crates/core/bootstrap/**`（`mount_agent_coordination` → `mount_subagent` + `mount_agent_team`；`default_plan` 两条目；`host_activity`、`serving`、`runtime_facade`（admission OR 两侧）、`observability`（双 target）；Cargo.toml 依赖；相关测试含 `agent_coordination_startup.rs` 的 4→6 工具名断言）

- [ ] 双挂载（预挂孤儿成员对账归 team mount；fs/工具运行时缺席 WARN 跳过两侧同口径）
- [ ] 验证：`cargo check -p codeagent-core-bootstrap --all-targets` → `cargo test -p codeagent-core-bootstrap --test sdv_runtime_facade_coordination --test session_attachment_injection`

### Task 8: 三个消费方迁移

**Files:**
- Modify: `skill-command-contracts`、`hook-management`、`session-controller`（Cargo.toml + import/槽类型/错误名，spec §5 逐文件清单）

- [ ] 验证：`cargo test -p skill-command-contracts -p codeagent-plugin-hook-management -p codeagent-plugin-session-controller`

### Task 9: 删旧 + 全量验证 + 文档

**Files:**
- Delete: `crates/core/plugins/execution-and-scheduling/agent-coordination/`、`crates/core/contracts/agent-coordination-contracts/`
- Modify: 根 `Cargo.toml`（members/deps 清理）、活文档（spec §7 清单：plugin-boundaries.md 表行、两个 01-overview 横幅、08-project-structure 等）

- [ ] 删旧 crate；`cargo fmt --all -- --check`
- [ ] `cargo check --workspace --all-targets --locked`
- [ ] `cargo test -p subagent-contracts -p agent-team-contracts -p agent-task-jobs-adapter -p codeagent-plugin-subagent -p codeagent-plugin-agent-team -p skill-command-contracts -p codeagent-plugin-hook-management -p codeagent-plugin-session-controller`
- [ ] `python -B scripts/generate_core_plugin_catalog.py --check`；`check_ssot_layout.py`（82→83 IDs、78→79 MVP、reserved 4）；`check_plugin_boundaries.py`；`check_test_layout.py`
- [ ] 残留 grep（spec §8 范围：代码与活文档归零）
- [ ] `worktree_ready_for_review` 交付（含黑盒验证层说明：bootstrap 集成套件 + 装配断言 + 可选 REST 冒烟）
