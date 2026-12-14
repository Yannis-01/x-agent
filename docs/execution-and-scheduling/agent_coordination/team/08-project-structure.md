# Agent协同 · Agent Team 设计：插件工程结构树

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.4 节的「1. 插件工程结构树」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.4 类或组件设计

**实现状态：✅ 已落地（Team 侧）。** 团队契约在本仓 `crates/core/contracts/agent-coordination-contracts` 的 `team` 模块（`services.rs` 发布 `AgentCoordinationService`，`Service::NAME = "codeagent.agent.coordination"`），插件在 `crates/core/plugins/execution-and-scheduling/agent-coordination`；`contracts/core-plugins.json` 中 `agent_coordination` 为 `delivery: "mvp"`、`package: "codeagent-plugin-agent-coordination"`。任务侧已由任务注册表 `TaskJobsService`（`codeagent.execution.task-jobs`，槽在契约仓 `task-jobs-contracts::services`）提供，本插件按 `TaskRuntimePort` + `TaskJobsRuntime` 适配；服务是必需依赖（2026-12-14 起），`DisabledTaskRuntime` 桩已删除。本节给出**实际**结构。

> **cloudmodeling 类图说明**：Rust trait/struct 不适用 UML 类图，本节用文本结构树（crate/模块结构树）+ Rust trait/struct 代码块替代 UML 类图。`TeamCoordinator` 聚合结构 + 六层内部 trait + 上游服务槽关系见 §2.1 与 §2.2 的代码块。

### 1. 插件工程结构树

```text
crates/core/contracts/agent-coordination-contracts/     # 本仓契约 crate（team 部分）
└── src/team/
    ├── mod.rs
    ├── type.rs                 # TeamManifest/Member/MemberInfo/MemberDetail/TeamInfo/TeamSummary/
    │                           # Identity/MembershipPointer/MailboxEntry/MailboxCursor/StructuredMessage/
    │                           # LivenessReport/HeartbeatThresholds/各 *Request 与 *Result
    └── api.rs                  # AgentTeam trait（13 方法，全部 BoxFuture）

crates/core/plugins/execution-and-scheduling/agent-coordination/
├── Cargo.toml                  # package.metadata.codeagent: domain/plugin_id/logical_plugins
├── src/plugin.rs               # Cordis 适配：inject 声明九个必需 + 可选服务；apply 发布服务槽、注册四个工具与静态段、一个有序 defer
├── src/plugin/factory.rs
├── src/descriptor.rs           # core_plugin_catalog::find("agent_coordination")
├── src/lib.rs
├── src/config.rs               # AgentCoordinationConfig（teams_root）+ GateSettings
├── src/error.rs                # 上游错误 → AgentCoordinationError 的映射
├── src/context.rs              # 可信调用方视图（CallerView）
├── src/ports/
│   ├── mod.rs                  # 端口模块声明（重导出 TaskJobsRuntime）
│   └── task_jobs.rs            # TaskJobsRuntime：把 TaskRuntimePort 映射到任务注册表（is_available 恒 true）
├── src/tools/                  # 四个工具定义与执行体（执行体写在 ToolDefinition 内）
│   ├── mod.rs                  # 工具名常量、tool_source_id、feature_disabled 错误码
│   ├── agent_tool.rs           # Agent：普通派发 + 团队派生（团队开关关闭时该分支固定 feature_disabled）
│   ├── team_tools.rs           # TeamCreate（Explicit Exclusive）/ TeamDelete
│   └── message_tool.rs         # SendMessage
├── src/team/
│   ├── mod.rs                  # TeamCoordinator（聚合）+ TeamPorts + TeamSessionState；13 个端口方法的实现
│   ├── types.rs                # TeamPaths（三处 ensure_* + remove_team_dir）/ TeamSessionState 等内部类型
│   ├── archive.rs              # TeamArchive：FileStore 原子写 + revision CAS + 损坏判别
│   ├── mailbox.rs              # Mailbox：每 (发送者,收件人) 一个 jsonl + 收件人游标
│   ├── identity.rs             # IdentityResolver：session-meta 六键指针 + 档案反查
│   ├── location.rs             # LocationAdapter：本期仅 InProcessLocation，分屏后置
│   ├── lifecycle.rs            # MemberLifecycle：派生/结算/状态迁移/唤醒 leader
│   ├── members.rs              # MemberLedger：后台轮次台账（spawn/cancel/drain/running_rounds）
│   ├── liveness.rs             # 运行时信号推导 phase + 阈值（不落心跳文件）
│   ├── shutdown.rs             # ShutdownCoordinator：request_shutdown（先 CAS 名册再幂等投递）/ handle_close_rejection / 强杀
│   ├── approval.rs             # ApprovalBridge：身份填充 + 答复桥接（上游是 ApprovalReplyPort）
│   ├── recovery.rs             # OrphanSweeper：孤儿回收四判据
│   └── attachments.rs          # 静态段 + 序列化注册
└── tests/                      # plugin.rs / contract.rs / team_*.rs / unit/ / support/ / fixtures/
```

**契约位置（易错项）**：本插件的契约 crate 在**本仓** `crates/core/contracts/agent-coordination-contracts`——Service 槽（`AgentCoordinationService`，`Service::NAME = "codeagent.agent.coordination"`，**无** `.v0` 后缀）在 `services.rs`，领域端口（`Subagent`/`AgentTeam` 与 `Identity`/`MemberInfo` 等）在 `subagent/`、`team/` 子模块。**这是对本设计的有意修订**（原稿写"CodeAgentContracts 仓"）：外仓只能经默认分支 git 依赖引用，worktree 内无法编译验证。传输 DTO 仍在 `core-wire`（`events::team`、`v2::team`），事件语义在 `core-domain-events`；REST 与事件**均未落地**。

**插件形态与合并设计的关系**：合并设计的目标态是**两个包**——Task（`codeagent.execution.task`，包 `agent-task`）与 Collaboration（`codeagent.execution.collaboration`，包 `agent-collaboration`，内含 Subagent/Team/Workflow）；本轮交付的是**单 crate** `agent_coordination`（catalog `delivery: "mvp"`）。最终归位（保留独立 crate 还是并入 `agent-collaboration`）**待后续落地**，两种形态下 `AgentTeam` 的接口与数据模型不变。

**包与元数据**：包名 `codeagent-plugin-agent-coordination`；`package.metadata.codeagent` 声明 `domain = "execution-and-scheduling"`、`plugin_id = "agent_coordination"`、`logical_plugins = ["agent_coordination"]`。目录名用**连字符**（`agent-coordination`），crate 目录不在 `native/` 之下，也不使用下划线目录名。

**测试布局**：`tests/plugin.rs`（插件生命周期：`Factory`/`Activation`、`provide`、`defer` 注销）、`tests/contract.rs`（Factory/所有权）、`tests/team_*.rs`（集成：archive/mailbox/coordinator/members/recovery/shutdown/context）、`tests/unit/team/<module>/tests.rs`（单元，经 `#[cfg(test)]` + `#[path]` 入口）、`tests/support/`、`tests/fixtures/`。

**交付前置（四件套）已全部满足**：catalog 已改为 `package: "codeagent-plugin-agent-coordination"` / `delivery: "mvp"`；`scripts/check_ssot_layout.py` 与 `scripts/generate_core_plugin_catalog.py --check` 均退出码 0；crate 骨架（`src/plugin.rs`、`src/descriptor.rs`、`src/plugin/factory.rs`、`tests/plugin.rs`、`tests/contract.rs`）齐备。

