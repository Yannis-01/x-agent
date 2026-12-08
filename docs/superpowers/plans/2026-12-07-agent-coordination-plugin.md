# Agent 协同插件（agent_coordination）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 交付 `agent_coordination` 插件：契约 crate + 插件 crate，同步子代理与团队基础能力在 Cordis 装配与契约级假服务上端到端可跑，catalog 去 reserved，两份子文档同步。

**Architecture:** 一个契约 crate（服务槽 `AgentCoordinationService` + `Subagent`/`AgentTeam` 两个端口 + `TaskRuntimePort`）与一个插件 crate（`src/subagent/` 五层全 trait、`src/team/` 六层全 trait，四个工具注册，进程内成员轮次台账）。所有上游经 Cordis `ServiceRef` 消费；缺失的 Task 运行时用 `TaskRuntimePort` + `DisabledTaskRuntime` 表达。不修改 bootstrap。

**Tech Stack:** Rust 2024、`cordis-plugin-sdk`（服务槽/生命周期）、契约 crate（`core-contracts`/`agent-runtime-contracts`/`tool-execution-contracts`/`context-management-contracts`/`fs-contracts`/`storage-contracts`/`permission-contracts`/`configuration-and-feature-flags-contracts`）、`serde`/`serde_json`/`thiserror`/`chrono`/`tokio`/`uuid`。

**Spec:** `docs/superpowers/specs/2026-12-07-agent-coordination-plugin-design.md`

## Global Constraints

- 目录/命名：插件目录 `crates/core/plugins/execution-and-scheduling/agent-coordination`，包 `codeagent-plugin-agent-coordination`，`plugin_id = "agent_coordination"`，`logical_plugins = ["agent_coordination"]`，`domain = "execution-and-scheduling"`。
- 契约包 `agent-coordination-contracts`（目录 `crates/core/contracts/agent-coordination-contracts`）；服务名 `codeagent.agent.coordination`（无 `.v0`）。
- 不改 `crates/core/bootstrap`；插件只依赖契约 crate 与 `cordis-plugin-sdk`，禁止插件间生产依赖。
- 对外标识统一 `core_contracts::{AgentId, SessionId}`；`agent_runtime_contracts::AgentId` 只在 `RunAgentRequest` 边界转换。
- 契约 crate 禁止 `std::fs`；插件 `std::fs` 只允许出现在 `team/types.rs` 的 `TeamPaths` 两处（建目录）。
- 所有结构体字段与所有方法都要写注释；函数职责单一、显式优于隐式；不用 `unsafe`。
- 测试布局：`tests/` 与 `src/` 同级；单元测试 `tests/unit/<模块>/tests.rs`，在所属源模块用 `#[cfg(test)] #[path = "…"] mod tests;` 声明入口；集成测试 `tests/<snake_case>.rs`；辅助在 `tests/support/`、夹具在 `tests/fixtures/`。`src/` 内不放测试。
- 日志：固定一句话正文 + 属性；不写提示词、模型响应、工具参数/输出、本机绝对路径。
- 提交标题 `[Feature] 一句话`；若本地启用了 `commit-msg` 钩子，按 `.gitmessage` 模板补字段。
- 每个任务结束跑：`cargo test -p codeagent-plugin-agent-coordination`（或该任务指定的测试目标）；最终跑 `cargo check --workspace --all-targets --locked`。

## Review Focus

1. **同一父会话并发派发到上限**（10）：第 11 个必须拒绝，且失败/取消路径不得泄漏计数 → T8 的门控测试。
2. **两个成员几乎同时写同一团队档案**：`revision` 冲突必须重读合并后重试一次，不得静默覆盖 → T17 的档案测试。
3. **消息箱文件半行 JSON 或损坏**：读失败必须与"无新消息"区分，单文件损坏不阻塞其他发送者 → T18 的测试。
4. **代次退出时成员轮次仍在跑**：清理必须 cancel + join，不得留下写档案的孤儿任务 → T21/T27 的台账测试。
5. **工具参数非法**（缺 `prompt`、未知字段、超长）：必须在 `with_validate_input` 阶段拒绝并给出可读错误，不进入执行体 → T16 的测试。

---

## 文件结构

```text
crates/core/contracts/agent-coordination-contracts/
├── Cargo.toml
└── src/{lib.rs,error.rs,services.rs,ports.rs,subagent/{mod.rs,type.rs,api.rs},team/{mod.rs,type.rs,api.rs}}

crates/core/plugins/execution-and-scheduling/agent-coordination/
├── Cargo.toml
├── src/{lib.rs,descriptor.rs,plugin.rs,plugin/factory.rs,config.rs,error.rs,context.rs,service.rs}
├── src/tools/{mod.rs,agent_tool.rs,team_tools.rs,message_tool.rs}
├── src/subagent/{mod.rs,types.rs,definition.rs,dispatch.rs,gating.rs,execute_sync.rs,execute_background.rs,execute_inherited.rs,result.rs,recovery.rs}
├── src/team/{mod.rs,types.rs,archive.rs,mailbox.rs,identity.rs,location.rs,lifecycle.rs,members.rs,liveness.rs,shutdown.rs,approval.rs,recovery.rs,attachments.rs}
└── tests/{plugin.rs,contract.rs,subagent_dispatch.rs,subagent_lifecycle.rs,team_archive.rs,team_mailbox.rs,team_members.rs}
    tests/unit/subagent/{definition,dispatch,gating,result,recovery}/tests.rs
    tests/unit/team/{archive,mailbox,identity,members,liveness,shutdown,recovery}/tests.rs
    tests/support/{fake_services.rs,harness.rs,fixtures.rs}
```

任务按依赖顺序：契约（T1–T6）→ 插件骨架与子代理（T7–T16）→ 团队（T17–T25）→ 装配与工具（T26–T27）→ 门禁与文档（T28–T29）。

---

### Task 1: 契约 crate 骨架、错误类型与服务槽

**Files:**
- Create: `crates/core/contracts/agent-coordination-contracts/Cargo.toml`
- Create: `crates/core/contracts/agent-coordination-contracts/src/lib.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/src/error.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/src/services.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/tests/service_slot.rs`
- Modify: `Cargo.toml`（`members` + `[workspace.dependencies]`）

**Interfaces:**
- Produces: `agent_coordination_contracts::{AgentCoordinationError, AgentCoordinationService}`；`AgentCoordinationService { pub subagent: Arc<dyn Subagent>, pub team: Arc<dyn AgentTeam> }`，`Service::NAME = "codeagent.agent.coordination"`。

- [ ] **Step 1: 写失败测试**

`tests/service_slot.rs`：
```rust
use agent_coordination_contracts::AgentCoordinationService;
use cordis_rs::Service;

#[test]
fn the_service_slot_keeps_its_published_name() {
    assert_eq!(AgentCoordinationService::NAME, "codeagent.agent.coordination");
}

#[test]
fn errors_name_the_thing_that_failed() {
    let error = agent_coordination_contracts::AgentCoordinationError::AgentTypeNotFound {
        agent_type: "reviewer".into(),
    };
    assert_eq!(error.to_string(), "agent type reviewer was not found");
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p agent-coordination-contracts --test service_slot`
Expected: FAIL，`error[E0432]: unresolved import agent_coordination_contracts`

- [ ] **Step 3: 建 crate 与最小实现**

`Cargo.toml`：`name = "agent-coordination-contracts"`、`edition = "2024"`、`license = "MIT"`，依赖 `cordis-rs`、`core-contracts`、`agent-runtime-contracts`、`serde = { version = "1", features = ["derive"] }`、`serde_json = "1"`、`thiserror = "2"`、`chrono = "0.4"`，全部按 `crates/core/contracts/subagent-management-contracts/Cargo.toml` 的写法（`cordis-rs = { workspace = true }`，其余字面版本）。
`src/error.rs`：`#[non_exhaustive] pub enum AgentCoordinationError`，变体与 `Display` 文案见设计 §6.1；所有变体带注释。
`src/services.rs`：如上 `AgentCoordinationService` + `impl cordis_rs::Service`，字段带注释。
`src/lib.rs`：`pub mod error; pub mod services; pub use error::AgentCoordinationError; pub use services::AgentCoordinationService;`（此时 `Subagent`/`AgentTeam` 尚未定义 → 先用 `pub mod subagent;` 空占位会失败，因此本任务把两个字段暂改为编译期不存在：先不声明字段，T3/T5 再加。**注意**：本步让 `AgentCoordinationService` 只有 `pub name: &'static str` 占位字段不可接受——改为本任务只发布 `error.rs` + `services.rs` 的**类型别名**，字段在 T3/T5 补齐：先定义 `pub struct AgentCoordinationService;` 并标注 `// 端口在 T3/T5 补齐`）。
根 `Cargo.toml` `members` 增 `crates/core/contracts/agent-coordination-contracts`，`[workspace.dependencies]` 增 `agent-coordination-contracts = { path = "crates/core/contracts/agent-coordination-contracts" }`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p agent-coordination-contracts --test service_slot`
Expected: PASS（2 passed）

- [ ] **Step 5: 提交**

```bash
git add Cargo.toml crates/core/contracts/agent-coordination-contracts
git commit -m "[Feature] 新增 Agent 协同契约 crate 骨架与服务槽"
```

---

### Task 2: subagent 数据类型

**Files:**
- Create: `crates/core/contracts/agent-coordination-contracts/src/subagent/mod.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/src/subagent/type.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/tests/subagent_types.rs`

**Interfaces:**
- Produces: `CallerContext { session_id: SessionId, agent_id: AgentId, agent_type: Option<String> }`、`DispatchInput`、`RunMode`、`IsolationMode`、`DispatchResult`、`SyncResult`、`BackgroundResult`、`InheritedResult`、`SubagentStatus`、`SubagentForm`、`SubagentTask`、`SubagentResult`、`TerminateResult`、`ResumeResult`、`ResultOwner`、`RecoveryCandidate`、`RecoveryCandidateErrorType`、`RecoveryCandidateStatus`、`RecoveryAttempt`、`RecoveryPipelineResult`。

- [ ] **Step 1: 写失败测试**

`tests/subagent_types.rs`：
```rust
use agent_coordination_contracts::subagent::*;
use core_contracts::{AgentId, SessionId};

#[test]
fn dispatch_result_is_tagged_by_form() {
    let sync = DispatchResult::Sync(SyncResult {
        content: None,
        tool_calls: 0,
        duration_ms: 12,
        usage: Default::default(),
        agent_id: AgentId::from("agent-1"),
        actual_form: SubagentForm::Sync,
    });
    let json = serde_json::to_value(&sync).unwrap();
    assert_eq!(json["form"], "Sync");
}

#[test]
fn recovery_candidates_keep_their_classification() {
    let candidate = RecoveryCandidate {
        agent_id: AgentId::from("agent-1"),
        error_type: RecoveryCandidateErrorType::RateLimit,
        status: RecoveryCandidateStatus::RecommendedRetry,
        summary: "no output".into(),
    };
    let json = serde_json::to_value(&candidate).unwrap();
    assert_eq!(json["error_type"], "rate_limit");
    assert_eq!(json["status"], "recommended_retry");
}

#[test]
fn caller_context_carries_the_dispatching_agent() {
    let caller = CallerContext {
        session_id: SessionId::from("session-1"),
        agent_id: AgentId::from("lead"),
        agent_type: None,
    };
    assert_eq!(caller.agent_id.as_str(), "lead");
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p agent-coordination-contracts --test subagent_types`
Expected: FAIL，`unresolved import agent_coordination_contracts::subagent`

- [ ] **Step 3: 实现 `subagent/type.rs`**

按设计 §6.1 的类型清单逐项定义，全部 `#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]`（时间字段用 `chrono::DateTime<chrono::Utc>`，路径用 `std::path::PathBuf`）。要点：`DispatchResult` 用 `#[serde(tag = "form")]`；`RecoveryCandidateErrorType`/`RecoveryCandidateStatus` 用 `#[serde(rename_all = "snake_case")]`；`RunMode`/`IsolationMode` 同风格；`SubagentTask` 含 `submission_id: Option<String>`；`SubagentResult.usage: Option<UsageSummary>`。每个字段写一行注释。`subagent/mod.rs` 导出 `type` 与（T3 的）`api`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p agent-coordination-contracts --test subagent_types`
Expected: PASS（3 passed）

- [ ] **Step 5: 提交**

```bash
git add crates/core/contracts/agent-coordination-contracts
git commit -m "[Feature] 补齐子代理契约数据类型"
```

---

### Task 3: `Subagent` 端口

**Files:**
- Create: `crates/core/contracts/agent-coordination-contracts/src/subagent/api.rs`
- Modify: `crates/core/contracts/agent-coordination-contracts/src/services.rs`（补 `subagent` 字段）
- Modify: `crates/core/contracts/agent-coordination-contracts/tests/service_slot.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/tests/subagent_api.rs`

**Interfaces:**
- Consumes: T2 的类型。
- Produces: `pub type BoxFuture<'a, T>`；`pub trait Subagent` 八个方法（`dispatch`、`terminate`、`resume_stopped`、`query_recovery_candidates`、`batch_recover`、`get_subagent_result`、`wait_subagents`、`list_subagents`），全部 `fn … -> BoxFuture<'a, Result<_, AgentCoordinationError>>`。

- [ ] **Step 1: 写失败测试**

`tests/subagent_api.rs`：用一个内存桩实现 `Subagent`，断言 `Arc<dyn Subagent>` 可构造且 `dispatch` 返回同步结果。
```rust
struct Stub;
impl Subagent for Stub {
    fn dispatch<'a>(&'a self, _: DispatchInput, caller: CallerContext)
        -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            Ok(DispatchResult::Sync(SyncResult { content: Some(caller.agent_id.to_string()), ..Default::default() }))
        })
    }
    // 其余七个方法各返回 Err(AgentCoordinationError::Internal { detail: "stub".into() })
}
#[test]
fn the_port_is_object_safe() {
    let port: std::sync::Arc<dyn Subagent> = std::sync::Arc::new(Stub);
    let out = futures_lite::future::block_on(port.dispatch(DispatchInput::default(), CallerContext::default()));
    assert!(matches!(out, Ok(DispatchResult::Sync(_))));
}
```
`SyncResult` 需要 `Default`（本步给 `SyncResult` 加 `#[derive(Default)]`，并把 `agent_id` 默认值改成 `AgentId::default()`）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p agent-coordination-contracts --test subagent_api`
Expected: FAIL，`trait Subagent is not implemented`

- [ ] **Step 3: 实现 `subagent/api.rs` 并接到服务槽**

`api.rs` 定义 `BoxFuture` 与 `Subagent`（每个方法一行注释说明职责与错误约定）。`services.rs` 改为：
```rust
pub struct AgentCoordinationService {
    /// 子代理端口。
    pub subagent: Arc<dyn Subagent>,
    /// 团队端口。
    pub team: Arc<dyn AgentTeam>,
}
```
（`AgentTeam` 在 T5 才存在 → 本步先只加 `subagent` 字段，T5 补 `team`；`tests/service_slot.rs` 相应断言 `NAME` 不变。）对象安全测试用 `futures-lite` 阻塞会引入新依赖；改用 `tokio::runtime::Runtime::new().unwrap().block_on(...)`，并把 `tokio = { version = "1", features = ["rt", "macros"] }` 加到 dev-dependencies。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p agent-coordination-contracts`
Expected: PASS（全部测试）

- [ ] **Step 5: 提交**

```bash
git add crates/core/contracts/agent-coordination-contracts
git commit -m "[Feature] 新增 Subagent 端口与服务槽字段"
```

---

### Task 4: team 数据类型

**Files:**
- Create: `crates/core/contracts/agent-coordination-contracts/src/team/mod.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/src/team/type.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/tests/team_types.rs`

**Interfaces:**
- Produces: 设计 §6.1 的 team 类型全集（`TeamManifest`/`Member`/`TeamInfo`/`TeamSummary`/`Identity`/`MembershipPointer`/`MailboxEntry`/`MailboxCursor`/`StructuredMessage`/`MemberStatus`/`MemberOperationStatus`/`MemberOperationResult`/`MemberInfo`/`MemberDetail`/`CreateTeamRequest`/`CreateMemberRequest`/`SendMessageRequest`/`SendMessageResult`/`SetMemberModesRequest`/`MemberModeChange`/`ModeChangeResult`/`LivenessReport`/`MemberPhase`/`HeartbeatThresholds`/`RuntimeLocation`/`RuntimeBackend`/`TeamBackend`/`TeamRole`/`MemberModel`）。

- [ ] **Step 1: 写失败测试**

`tests/team_types.rs`：
```rust
#[test]
fn the_membership_pointer_has_six_keys() {
    let pointer = MembershipPointer {
        team_id: "team-1".into(), team_name: "refactor".into(),
        member_id: "member-1".into(), member_name: "explorer".into(),
        color: Some("blue".into()), role: TeamRole::Member,
    };
    let json = serde_json::to_value(&pointer).unwrap();
    let keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys.len(), 6);
    assert_eq!(json["role"], "member");
}

#[test]
fn structured_messages_are_tagged_by_type() {
    let message = StructuredMessage::CloseRequest { request_id: "req-1".into(), expires_at: None };
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(json["type"], "close_request");
}

#[test]
fn mailbox_cursors_are_per_sender() {
    let cursor = MailboxCursor { revision: 3, cursors: [("leader".to_string(), SenderCursor { last_read_seq: 7, read_at: chrono::Utc::now() })].into_iter().collect() };
    assert_eq!(cursor.cursors["leader"].last_read_seq, 7);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p agent-coordination-contracts --test team_types`
Expected: FAIL，`unresolved import agent_coordination_contracts::team`

- [ ] **Step 3: 实现 `team/type.rs`**

逐项定义并写字段注释。要点：`StructuredMessage` 用 `#[serde(tag = "type", rename_all = "snake_case")]`，六个变体（`IdleReport`/`CloseRequest`/`CloseRejection`/`TaskAssignment`/`RuleUpdate`/`ModeSetRequest`）；`MemberStatus`/`MemberOperationStatus`/`TeamRole`/`TeamBackend`/`MemberPhase` 用 `#[serde(rename_all = "snake_case")]`（`TeamRole::{Leader,Member}` → `"leader"`/`"member"`）；`MembershipPointer` 六字段 snake_case；`HeartbeatThresholds` 用 `Duration` 不序列化（只做进程内常量）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p agent-coordination-contracts --test team_types`
Expected: PASS（3 passed）

- [ ] **Step 5: 提交**

```bash
git add crates/core/contracts/agent-coordination-contracts
git commit -m "[Feature] 补齐团队契约数据类型"
```

---

### Task 5: `AgentTeam` 端口

**Files:**
- Create: `crates/core/contracts/agent-coordination-contracts/src/team/api.rs`
- Modify: `crates/core/contracts/agent-coordination-contracts/src/services.rs`（补 `team` 字段）
- Modify: `crates/core/contracts/agent-coordination-contracts/tests/service_slot.rs`

**Interfaces:**
- Consumes: T4 类型、T3 的 `BoxFuture`。
- Produces: `pub trait AgentTeam`，13 个方法：`create_team`、`disband_team`、`create_member`、`send_message`、`shutdown_member`、`terminate_member`、`list_teams`、`set_member_modes`、`get_member_detail`、`resolve_identity`、`restore_team_context`、`cleanup_orphan_teams`、`check_heartbeat`。

- [ ] **Step 1: 写失败测试**

`tests/service_slot.rs` 追加：
```rust
#[test]
fn the_slot_holds_both_ports() {
    fn assert_service<S: cordis_rs::Service>() {}
    assert_service::<AgentCoordinationService>();
    let _: fn(std::sync::Arc<dyn agent_coordination_contracts::Subagent>, std::sync::Arc<dyn agent_coordination_contracts::AgentTeam>) -> AgentCoordinationService =
        |subagent, team| AgentCoordinationService { subagent, team };
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p agent-coordination-contracts --test service_slot`
Expected: FAIL，`struct AgentCoordinationService has no field named team`

- [ ] **Step 3: 实现 `team/api.rs` 并补服务槽字段**

每个方法一行注释（职责 + 失败语义）；`services.rs` 补 `pub team: Arc<dyn AgentTeam>`，并 `pub use team::AgentTeam;`、`pub use subagent::Subagent;`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p agent-coordination-contracts`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/contracts/agent-coordination-contracts
git commit -m "[Feature] 新增 AgentTeam 端口"
```

---

### Task 6: `TaskRuntimePort` 与任务值类型

**Files:**
- Create: `crates/core/contracts/agent-coordination-contracts/src/ports.rs`
- Modify: `crates/core/contracts/agent-coordination-contracts/src/lib.rs`
- Create: `crates/core/contracts/agent-coordination-contracts/tests/ports.rs`

**Interfaces:**
- Produces: `TaskId`（newtype，`new`/`as_str`/`Display`）、`TaskHandle { task_id, attempt }`、`TaskRegistration`、`TaskKind`、`TaskProgress`、`TaskTerminalResult`、`TaskTerminalStatus`、`TaskSnapshot`、`TaskStatus`、`CancelOrigin`、`QuotaReservation`、`OutputRef`、`TaskError`、`pub trait TaskRuntimePort`（`is_available`/`register`/`mark_running`/`progress`/`finish`/`stop`）。

- [ ] **Step 1: 写失败测试**

`tests/ports.rs`：
```rust
struct Disabled;
impl TaskRuntimePort for Disabled {
    fn is_available(&self) -> bool { false }
    fn register(&self, _: TaskRegistration) -> Result<TaskHandle, TaskError> { Err(TaskError::Unavailable) }
    // 其余方法同样返回 Err(TaskError::Unavailable)
}

#[test]
fn a_disabled_task_runtime_is_discoverable_and_refuses_work() {
    let port: std::sync::Arc<dyn TaskRuntimePort> = std::sync::Arc::new(Disabled);
    assert!(!port.is_available());
    assert_eq!(port.register(TaskRegistration::default()).unwrap_err(), TaskError::Unavailable);
}
```
（`TaskRegistration`/`TaskError` 需 `Default` 与 `PartialEq`。）

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p agent-coordination-contracts --test ports`
Expected: FAIL，`unresolved import agent_coordination_contracts::TaskRuntimePort`

- [ ] **Step 3: 实现 `ports.rs`**

同步方法（无 `BoxFuture`），每方法注释说明"谁在何时调用"。`TaskError` 为 `#[non_exhaustive]` 枚举（`Unavailable`/`NotFound`/`Conflict`/`QuotaExhausted`/`InvalidInput(String)`），`PartialEq`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p agent-coordination-contracts`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/contracts/agent-coordination-contracts
git commit -m "[Feature] 新增 Task 运行时端口"
```

---

### Task 7: 插件 crate 骨架、配置与描述符

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-coordination/Cargo.toml`
- Create: `…/agent-coordination/src/{lib.rs,descriptor.rs,config.rs,error.rs,context.rs,plugin.rs}`
- Create: `…/agent-coordination/src/plugin/factory.rs`
- Create: `…/agent-coordination/tests/contract.rs`
- Modify: `Cargo.toml`（members）、`contracts/core-plugins.json`、`crates/core/contracts/core-plugin-catalog`（生成物）

**Interfaces:**
- Consumes: `agent-coordination-contracts`、`core-plugin-catalog`。
- Produces: `DESCRIPTOR: &'static LogicalPluginDescriptor`、`PLUGIN_ID: &str`、`AgentCoordinationConfig { tool_authority: Arc<ToolAuthority>, teams_root: PathBuf, gates: GateSettings }`、`GateSettings { max_nested_depth: u32, max_running_subagents_per_session: u32, sync_background_hint_ms: u64 }` + `GateSettings::from_env()`、`AgentCoordinationPlugin`、`Factory`、`Activation`。

- [ ] **Step 1: 写失败测试**

`tests/contract.rs`：
```rust
#[test]
fn the_plugin_is_registered_in_the_catalog() {
    assert_eq!(codeagent_plugin_agent_coordination::PLUGIN_ID, "agent_coordination");
    assert_eq!(codeagent_plugin_agent_coordination::DESCRIPTOR.crate_name, Some("codeagent_plugin_agent_coordination"));
}

#[tokio::test]
async fn factory_rejects_a_component_from_another_logical_owner_before_prepare() {
    // Foreign 组件同 subagent-management/tests/contract.rs 的写法
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let error = codeagent_plugin_agent_coordination::Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn gate_settings_fall_back_to_documented_defaults() {
    let gates = codeagent_plugin_agent_coordination::GateSettings::from_pairs(&[]);
    assert_eq!((gates.max_nested_depth, gates.max_running_subagents_per_session), (5, 10));
    let gates = codeagent_plugin_agent_coordination::GateSettings::from_pairs(&[("CODEAGENT_MAX_NESTED_AGENT_DEPTH", "3")]);
    assert_eq!(gates.max_nested_depth, 3);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test contract`
Expected: FAIL，`error[E0433]: failed to resolve: use of unresolved module or unlinked crate`

- [ ] **Step 3: 建 crate 骨架**

`Cargo.toml`：`[package.metadata.codeagent] domain = "execution-and-scheduling"`、`plugin_id = "agent_coordination"`、`logical_plugins = ["agent_coordination"]`；依赖 `cordis-plugin-sdk`、`agent-coordination-contracts`、`core-plugin-catalog`（path）、`tool-execution-contracts`、`agent-runtime-contracts`、`core-contracts`、`context-management-contracts`、`fs-contracts`、`storage-contracts`、`permission-contracts`、`configuration-and-feature-flags-contracts`、`serde`、`serde_json`、`thiserror`、`chrono`、`tokio`（`features = ["rt","sync","time","macros"]`）、`uuid`（`features = ["v4"]`）、`tracing`；dev：`tempfile`、`tokio`（`rt-multi-thread`,`macros`,`test-util`）。
`descriptor.rs`：`core_plugin_catalog::find("agent_coordination").expect(...)`。
`config.rs`：如上类型；`GateSettings::from_pairs(&[(&str, &str)])`（便于测试，生产用 `from_env` 调它并读 `std::env::var`；四个兼容变量名见设计 §9 #5/#6）。
`error.rs`：`pub(crate) fn agent_error(&AgentError) -> AgentCoordinationError` 等映射函数（先只实现 `AgentError`）。
`context.rs`：`pub struct CallerView { pub session_id: SessionId, pub agent_id: AgentId }` + `CallerView::from_tool_context(&ToolCallContext)`（用 `access().caller()`）。
`plugin.rs`：`AgentCoordinationPlugin` 的 `prepare`（校验配置：`teams_root` 必须绝对路径）与 `inject` 全量声明；`apply` 暂时只 `provide` 一个未就绪的服务会失败——本任务 `apply` 返回 `Err(io::Error::other("not assembled yet"))`，T27 补全；`plugin/factory.rs` 同 `subagent-management` 的写法。
`contracts/core-plugins.json`：`package` 填 `codeagent-plugin-agent-coordination`，`delivery` 改 `"mvp"`；随后 `python -B scripts/generate_core_plugin_catalog.py` 重新生成 catalog（否则 `DESCRIPTOR` 仍是 `crate_name: None`）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test contract`
Expected: PASS（3 passed）

- [ ] **Step 5: 提交**

```bash
git add Cargo.toml crates/core crates/core/plugins/execution-and-scheduling/agent-coordination contracts/core-plugins.json
git commit -m "[Feature] 新增 Agent 协同插件骨架与配置"
```

---

### Task 8: 父会话状态与派发门控

**Files:**
- Create: `…/src/subagent/types.rs`
- Create: `…/src/subagent/gating.rs`
- Create: `…/src/subagent/mod.rs`（声明模块）
- Create: `…/tests/unit/subagent/gating/tests.rs`
- Modify: `…/src/subagent/gating.rs`（末尾 `#[cfg(test)] #[path = "../../../tests/unit/subagent/gating/tests.rs"] mod tests;`）

**Interfaces:**
- Produces: `ParentSessionState { pub rounds: u32, pub depth: u32, … }`（存储为 `RwLock<HashMap<SessionId, ParentSessionState>>` 由 T15 持有）、`DispatchGate::new(GateSettings)`、`DispatchGate::reserve(parent_session, depth) -> Result<GateSlot, AgentCoordinationError>`、`GateSlot::release(self)`（`Drop` 时释放）、`DispatchGate::running(parent_session) -> u32`、`DispatchGate::depth_of(agent_id) -> Option<u32>`、`DispatchGate::record_depth(agent_id, depth)`。

- [ ] **Step 1: 写失败测试**

`tests/unit/subagent/gating/tests.rs`：
```rust
#[test]
fn the_eleventh_concurrent_dispatch_is_refused_with_the_numbers() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let mut slots = Vec::new();
    for _ in 0..10 { slots.push(gate.reserve(&session, 0).expect("slot")); }
    let error = gate.reserve(&session, 0).unwrap_err();
    assert_eq!(error.to_string(), "10 running subagents exceed the limit 10");
}

#[test]
fn releasing_a_slot_lets_the_next_dispatch_through() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let first = gate.reserve(&session, 0).unwrap();
    first.release();
    assert_eq!(gate.running(&session), 0);
    gate.reserve(&session, 0).unwrap();
}

#[test]
fn depth_six_is_refused_and_depth_five_is_allowed() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let slot = gate.reserve(&session, 5).unwrap();
    assert_eq!(gate.reserve(&session, 6).unwrap_err().to_string(), "nested agent depth 6 exceeds the limit 5");
    slot.release();
}

#[test]
fn failed_dispatch_does_not_leak_a_slot() {
    let gate = DispatchGate::new(GateSettings::from_pairs(&[]));
    let session = SessionId::from("parent");
    let slot = gate.reserve(&session, 0).unwrap();
    drop(slot);
    assert_eq!(gate.running(&session), 0);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib gating`
Expected: FAIL，`cannot find struct DispatchGate in this scope`

- [ ] **Step 3: 实现 `types.rs` 与 `gating.rs`**

`gating.rs`：`RwLock<HashMap<SessionId, SessionCounters { running: u32, depth: u32 }>>` + `HashMap<AgentId, u32>`（深度台账）；`GateSlot` 在 `Drop` 与 `release` 中都释放（`released: bool` 保证幂等）；深度检查先于并发检查（错误优先级固定并写进注释）。
`types.rs`：`DispatchPlan { caller, parent_session_id, agent_id, parent_agent_id, form, definition_name, system_prompt, tool_policy, model, input, depth }`、`DispatchRecord { agent_id, caller, plan_snapshot: AgentOptions, registered_at, status, summary, error_type }`、`ParentSessionState { depth: u32, running: u32, tasks: HashMap<AgentId, SubagentTask>, records: HashMap<AgentId, DispatchRecord> }`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib gating`
Expected: PASS（4 passed）

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 新增子代理派发门控与父会话状态"
```

---

### Task 9: 定义层

**Files:**
- Create: `…/src/subagent/definition.rs`
- Create: `…/tests/unit/subagent/definition/tests.rs`

**Interfaces:**
- Consumes: `SubagentCatalogService::{get,list}`、`AgentDefinition`、`AgentConfig`、`AgentMode`、`AgentPermissionMode`、`IsolationMode`。
- Produces: `pub struct DefinitionLayer`、`impl SubagentDefinition for DefinitionLayer`（`resolve_definition(agent_type: Option<&str>, caller: &CallerContext) -> Result<ResolvedDefinition, AgentCoordinationError>`）、`ResolvedDefinition { definition_name: String, system_prompt: String, tool_policy: Option<ToolPolicy>, model: Option<ModelRef>, permission_mode: Option<String>, isolation: Option<IsolationMode>, max_turns: Option<u32>, background: bool }`、`fn general_purpose() -> ResolvedDefinition`（内置兜底定义，不查目录）、`fn tools_for(policy, depth, max_depth, inherit) -> ToolPolicy`（C3 规则：`allow=Some` 且非 fork 且 `depth < max` 时追加 `Agent`，`deny` 含 `Agent` 或 fork 不追加，去重排序）。

- [ ] **Step 1: 写失败测试**

`tests/unit/subagent/definition/tests.rs`（用 `tests/support/fake_services.rs` 里的 `FakeCatalog`，T9 先在本任务内建最小桩，T16 再抽到 support）：
```rust
#[tokio::test]
async fn a_primary_only_definition_cannot_be_dispatched_as_a_subagent() {
    // catalog 返回 mode = Primary 的定义
    let error = layer.resolve_definition(Some("lead-only"), &caller).await.unwrap_err();
    assert_eq!(error.to_string(), "agent type lead-only is not usable as a subagent");
}

#[tokio::test]
async fn a_missing_definition_is_not_silently_replaced() {
    let error = layer.resolve_definition(Some("ghost"), &caller).await.unwrap_err();
    assert_eq!(error.to_string(), "agent type ghost was not found");
}

#[test]
fn the_agent_tool_is_appended_only_below_the_depth_limit() {
    let policy = ToolPolicy { allow: Some(vec!["read".into(), "bash".into()]), deny: vec![] };
    let deep = tools_for(Some(&policy), 5, 5, false);
    assert_eq!(deep.allow.unwrap(), vec!["bash".to_string(), "read".into()]);
    let shallow = tools_for(Some(&policy), 4, 5, false);
    assert_eq!(shallow.allow.unwrap(), vec!["Agent".to_string(), "bash".into(), "read".into()]);
    let denied = ToolPolicy { allow: Some(vec!["read".into()]), deny: vec!["Agent".into()] };
    assert!(!tools_for(Some(&denied), 0, 5, false).allow.unwrap().contains(&"Agent".to_string()));
}

#[test]
fn model_strings_map_to_the_four_supported_shapes() {
    assert!(resolve_model(None).unwrap().is_none());
    assert!(resolve_model(Some("inherit")).unwrap().is_none());
    let explicit = resolve_model(Some("zhipu/glm5")).unwrap().unwrap();
    assert_eq!((explicit.provider.as_str(), explicit.model.as_str()), ("zhipu", "glm5"));
    let bare = resolve_model(Some("glm5")).unwrap().unwrap();
    assert_eq!((bare.provider.as_str(), bare.model.as_str()), ("", "glm5"));
    assert_eq!(resolve_model(Some("smallModel")).unwrap_err().to_string(), "model alias smallModel is not supported yet");
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib definition`
Expected: FAIL，`cannot find function resolve_model`

- [ ] **Step 3: 实现 `definition.rs`**

`resolve_definition`：`None` → 内置 `general_purpose()`；`Some(name)` → `catalog.get(name)`，`NotFound` → `AgentTypeNotFound`，`Invalid/Unavailable` → `CatalogueUnavailable`，`mode == Primary` → `AgentModeNotSubagent`。`resolve_model(&str)` 按四形态；`"inherit"` → `None`；含 `/` → 拆 provider/model；否则 provider 空；`smallModel`/`mainModel`/`deepModel` → `UnsupportedModelAlias`。`effort` → `ModelRef.reasoning_effort`（`AgentEffort::Level(n)` → `n.to_string()`，其余小写名）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib definition`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现子代理定义层"
```

---

### Task 10: 派发层（路由 + 门控 + 形态判定）

**Files:**
- Create: `…/src/subagent/dispatch.rs`
- Create: `…/tests/unit/subagent/dispatch/tests.rs`

**Interfaces:**
- Consumes: T8 `DispatchGate`、T9 `ResolvedDefinition`。
- Produces: `pub struct DispatchLayer { gate: DispatchGate, task_runtime_available: bool }`、`impl SubagentDispatch`（`route_and_gate(input, resolved, caller) -> Result<(DispatchPlan, GateSlot), AgentCoordinationError>`）、`fn decide_form(input, resolved, caller_depth) -> Result<SubagentForm, _>`。

- [ ] **Step 1: 写失败测试**

`tests/unit/subagent/dispatch/tests.rs`：
```rust
#[test]
fn the_router_prefers_inherit_then_named_then_general() {
    assert_eq!(decide_form(&input_inherit(), &general(), 0).unwrap(), SubagentForm::InheritFork);
    assert_eq!(decide_form(&input_named("reviewer"), &named(), 0).unwrap(), SubagentForm::Sync);
}

#[test]
fn a_nested_caller_may_not_dispatch_background_or_inherited() {
    assert_eq!(decide_form(&input_background(), &general(), 1).unwrap_err().to_string(),
        "nested agents may only dispatch synchronously");
    assert_eq!(decide_form(&input_inherit(), &general(), 1).unwrap_err().to_string(),
        "nested agents may only dispatch synchronously");
}

#[test]
fn background_without_a_task_runtime_degrades_to_sync() {
    assert_eq!(decide_form(&input_background(), &general(), 0).unwrap(), SubagentForm::Sync);
}

#[test]
fn a_definition_that_declares_background_runs_background_when_available() {
    let layer = DispatchLayer::with_available_task_runtime(GateSettings::from_pairs(&[]));
    assert_eq!(layer.decide(&input_default(), &background_definition(), 0).unwrap(), SubagentForm::Background);
}

#[test]
fn inherit_fork_is_refused_before_any_session_is_created() {
    let layer = DispatchLayer::with_available_task_runtime(GateSettings::from_pairs(&[]));
    assert_eq!(layer.decide(&input_inherit(), &general(), 0).unwrap_err().to_string(),
        "background execution is unavailable in this host");
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib dispatch`
Expected: FAIL，`cannot find function decide_form`

- [ ] **Step 3: 实现 `dispatch.rs`**

规则（写进注释，顺序固定）：① `inherit_context` → `InheritFork`；② 嵌套（`caller_depth > 0`）且请求后台/继承 → `NestedAsyncSubagentNotAllowed`；③ 定义 `background: true` 或 `run_mode == Background`：任务端口不可用 → `Sync`；可用且非嵌套 → `Background`；④ 其余 `Sync`。继承型在任务端口不可用时直接 `BackgroundUnavailable`（不建会话）。`route_and_gate` 生成 `agent_id = uuid::Uuid::new_v4()`、`parent_agent_id = Some(caller.agent_id)`、`depth = caller_depth + 1`，然后 `gate.reserve(...)`；门控失败不产生 `DispatchPlan`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib dispatch`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现子代理派发层与形态判定"
```

---

### Task 11: 同步执行

**Files:**
- Create: `…/src/subagent/execute_sync.rs`
- Create: `…/tests/subagent_dispatch.rs`
- Create: `…/tests/support/{mod.rs,fake_services.rs,harness.rs}`

**Interfaces:**
- Consumes: `SessionService::create_session`、`AgentRuntimeService::{run_agent,wait_submission}`、`DispatchPlan`。
- Produces: `pub struct SyncExecution`、`impl SubagentExecution for SyncExecution`；`CreateSessionParams` 构造：`session_id = plan.agent_id`、`parent_session_id = plan.parent_session_id`、`cwd`、`permission_mode`；`AgentOptions { agent_id: AgentId::from(plan.agent_id.as_str()), parent_agent_id, agent_name, agent_type, system_prompt, extras, tool_policy, model, source: "subagent" }`。

- [ ] **Step 1: 写失败测试**

`tests/subagent_dispatch.rs`（用 `tests/support/harness.rs` 的内存假服务）：
```rust
#[tokio::test]
async fn a_sync_dispatch_runs_one_session_and_projects_the_report() {
    let harness = Harness::new().await;
    let out = harness.subagent.dispatch(input("say hi"), caller()).await.unwrap();
    let DispatchResult::Sync(sync) = out else { panic!("expected sync") };
    assert_eq!(sync.content.as_deref(), Some("done"));
    assert_eq!(sync.actual_form, SubagentForm::Sync);
    assert!(harness.runtime.created_sessions().contains(&sync.agent_id));
}

#[tokio::test]
async fn a_second_dispatch_reuses_the_same_agent_options_field_by_field() {
    // 假 runtime 在 options 不一致时返回 AgentError::AgentOptionsConflict
}

#[tokio::test]
async fn a_cancelled_run_is_reported_as_cancelled_not_failed() {
    // 假 runtime 返回 SubmissionOutcome::CancelledBeforeStart
    // 断言 Err(AgentCoordinationError::Cancelled)
}
```
（`Harness` 同时实现 `Subagent` 的最小装配：`SyncExecution` + `FakeRuntime` + `FakeSession` + `FakeCatalog`。）

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test subagent_dispatch`
Expected: FAIL，`expected sync` 之外的编译错误（`Harness` 未实现）

- [ ] **Step 3: 实现 `execute_sync.rs` 与 `tests/support/`**

`execute_sync`：`create_session` → 记 `SessionError::AlreadyExists` → `AgentNotFound`；`run_agent` → 记 `submission_id`；`wait_submission` → `SubmissionOutcome::{Executed,CancelledBeforeStart,NotProcessed}` → `SyncResult { content: report.reply, tool_calls: usage 工具计数(0 若不可得), duration_ms: 计时, usage: report.usage, agent_id, actual_form }`；`LoopOutcome::{Completed,Stopped,Interrupted,Failed}` → 只有 `Completed` 与 `Stopped` 返回 Ok（`Stopped` 带 `content`），其余映射 `Runtime { detail }`。
`tests/support/fake_services.rs`：内存 `FakeSession`（记录 `CreateSessionParams`，返回 `SessionHandle`）、`FakeRuntime`（记录 `RunAgentRequest`，按脚本返回 `SubmissionReport`）、`FakeCatalog`；`harness.rs` 提供 `Harness::new()` 与 `subagent()`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test subagent_dispatch`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现同步子代理执行与假服务测试基座"
```

---

### Task 12: 后台降级与继承型拒绝

**Files:**
- Create: `…/src/subagent/execute_background.rs`
- Create: `…/src/subagent/execute_inherited.rs`
- Modify: `…/tests/subagent_dispatch.rs`

**Interfaces:**
- Consumes: `TaskRuntimePort`、`SessionForkService`（可选）、`DispatchPlan.form`。
- Produces: `pub struct BackgroundExecution`、`pub struct InheritedExecution`；两者都实现 `SubagentExecution`。

- [ ] **Step 1: 写失败测试**

追加到 `tests/subagent_dispatch.rs`：
```rust
#[tokio::test]
async fn background_degrades_to_sync_when_the_task_runtime_is_disabled() {
    let harness = Harness::new().await; // TaskRuntimePort = DisabledTaskRuntime
    let out = harness.subagent.dispatch(background_input(), caller()).await.unwrap();
    let DispatchResult::Sync(sync) = out else { panic!("expected degraded sync") };
    assert_eq!(sync.actual_form, SubagentForm::Sync);
    assert!(harness.ledger.is_empty(), "no task was registered");
}

#[tokio::test]
async fn inherited_dispatch_is_refused_before_forking_a_session() {
    let harness = Harness::new().await;
    let error = harness.subagent.dispatch(inherit_input(), caller()).await.unwrap_err();
    assert_eq!(error.to_string(), "background execution is unavailable in this host");
    assert!(harness.fork.calls().is_empty());
}

#[tokio::test]
async fn inherited_dispatch_reports_the_fork_stub_error_without_falling_back() {
    // SessionForkService 返回 ForkError::Persistence("session forking is not implemented")
    // 断言错误文案包含 "session forking is not implemented"，且没有创建普通会话
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test subagent_dispatch`
Expected: FAIL，`cannot find struct BackgroundExecution`

- [ ] **Step 3: 实现两态执行**

`execute_background`：端口 `is_available() == false` → 直接委托 `SyncExecution`（不登记任务）；可用 → `register` → `mark_running` → `run_agent` → 立即返回 `BackgroundResult { task_id, output_path: OutputRef.path, .. }`。
`execute_inherited`：`SessionForkService` 缺失或端口不可用 → `BackgroundUnavailable`（**在任何 fork/建会话之前**）；`fork_session(caller.agent_id)` → `ForkError::Persistence` → `BackgroundUnavailable { detail: "session forking is not implemented" }`（错误文案保留上游原因，便于区分桩与真失败）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test subagent_dispatch`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现后台降级与继承型拒绝路径"
```

---

### Task 13: 结果层与派发台账

**Files:**
- Create: `…/src/subagent/result.rs`
- Create: `…/tests/unit/subagent/result/tests.rs`
- Create: `…/tests/subagent_lifecycle.rs`

**Interfaces:**
- Produces: `pub struct ResultLayer`、`impl SubagentResult`：`notify_terminal(record, status, summary)`、`get_result(agent_id)`、`wait_many(ids, timeout)`、`list(parent_session)`；常量 `RESULT_MAX_CHARS = 8_000`、`WAKEUP_SUMMARY_MAX_CHARS = 120`；`fn truncate_tail(text, limit) -> String`（保留尾部）。

- [ ] **Step 1: 写失败测试**

`tests/unit/subagent/result/tests.rs`：
```rust
#[test]
fn long_results_are_truncated_keeping_the_tail() {
    let text = format!("{}{}", "head".repeat(3_000), "TAIL");
    let truncated = truncate_tail(&text, 100);
    assert!(truncated.ends_with("TAIL"));
    assert!(truncated.chars().count() <= 100);
}

#[tokio::test]
async fn a_terminal_status_is_notified_only_once() {
    let layer = ResultLayer::new();
    layer.notify_terminal("agent-1", SubagentStatus::Completed, Some("ok")).await.unwrap();
    layer.notify_terminal("agent-1", SubagentStatus::Failed, Some("boom")).await.unwrap();
    assert_eq!(layer.terminal_count("agent-1"), 1);
}

#[tokio::test]
async fn waiting_on_an_unknown_agent_times_out_with_its_current_state() {
    // wait_many 对未登记 id 返回 AgentNotFound
}
```

`tests/subagent_lifecycle.rs`：
```rust
#[tokio::test]
async fn a_completed_subagent_can_be_read_back_and_listed() { … }

#[tokio::test]
async fn terminate_aborts_then_disposes_the_child_session() { … }

#[tokio::test]
async fn terminate_of_a_foreign_agent_is_refused_as_not_owner() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib result`
Expected: FAIL，`cannot find function truncate_tail`

- [ ] **Step 3: 实现 `result.rs`**

台账：`RwLock<HashMap<AgentId, DispatchRecord>>`；`notify_terminal` 首终态生效并写 `terminal_at`；`get_result` 组 `SubagentResult`（`summary` 截断、`usage`、`error_type`）；`wait_many` 轮询台账（`tokio::time::sleep(50ms)`）直到全部终态或超时。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib result && cargo test -p codeagent-plugin-agent-coordination --test subagent_lifecycle`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现子代理结果层与派发台账"
```

---

### Task 14: 恢复层

**Files:**
- Create: `…/src/subagent/recovery.rs`
- Create: `…/tests/unit/subagent/recovery/tests.rs`

**Interfaces:**
- Consumes: 台账（T13）、`SessionService::open_session`、`AgentRuntimeService::run_agent`。
- Produces: `pub struct RecoveryLayer`、`impl SubagentRecovery`；`fn resume_stopped(agent_id, message)`、`fn candidates(parent) -> Vec<RecoveryCandidate>`、`fn batch_recover(parent, ids) -> RecoveryPipelineResult`。

- [ ] **Step 1: 写失败测试**

`tests/unit/subagent/recovery/tests.rs`：
```rust
#[tokio::test]
async fn resuming_after_a_process_restart_reports_the_missing_record() {
    let layer = RecoveryLayer::with_empty_ledger();
    let error = layer.resume_stopped(&AgentId::from("gone"), "continue").await.unwrap_err();
    assert_eq!(error.to_string(), "the dispatch record of gone is gone");
}

#[tokio::test]
async fn only_terminal_failures_with_a_known_class_are_candidates() {
    // 台账：failed(rate_limit)、failed(unknown)、completed、terminated
    let candidates = layer.candidates(&SessionId::from("parent"));
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].error_type, RecoveryCandidateErrorType::RateLimit);
}

#[test]
fn ids_that_are_not_candidates_are_rejected_not_ignored() {
    let result = layer.batch_recover(&SessionId::from("parent"), &[AgentId::from("ghost")]);
    assert_eq!(result.rejected_agent_ids, vec![AgentId::from("ghost")]);
    assert!(result.attempts.is_empty());
}

#[tokio::test]
async fn one_failed_recovery_does_not_stop_the_others() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib recovery`
Expected: FAIL，`cannot find struct RecoveryLayer`

- [ ] **Step 3: 实现 `recovery.rs`**

`resume_stopped`：台账无记录 → `SessionRecordMissing`；有记录且状态为 `Failed`/`Terminated` → `open_session(agent_id)`（`NotFound` → `SessionRecordMissing`）→ 用记录里的 `AgentOptions` 快照 `run_agent` → 返回 `ResumeResult`；状态 `Running` → `Internal { detail }`。候选：只取 `Failed` 且有 `error_type ∈ {rate_limit, api_error, no_response_requested}` 的记录，`status = RecommendedRetry`（无后续成功）/ `ManualRetry`（该父会话此后有其他成功终态）。`batch_recover`：过滤不在候选的 id 进 `rejected_agent_ids`，其余逐个 `resume_stopped`，单个失败进 `attempts`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib recovery`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现子代理续命与恢复候选"
```

---

### Task 15: `SubagentCoordinator` 聚合

**Files:**
- Create: `…/src/subagent/mod.rs`（补齐 `SubagentCoordinator`）
- Modify: `…/tests/subagent_dispatch.rs`、`…/tests/subagent_lifecycle.rs`（改用 coordinator）
- Create: `…/tests/support/harness.rs` 追加 `Harness::coordinator()`

**Interfaces:**
- Consumes: T9–T14 五层。
- Produces: `pub struct SubagentCoordinator`（持有五层 `Arc<dyn …>`、`Arc<dyn TaskRuntimePort>`、`ServiceRef` 组）、`impl Subagent for SubagentCoordinator`；`SubagentCoordinator::new(ports: SubagentPorts) -> Self`，`SubagentPorts` 结构体集中注入（所有字段带注释）。

- [ ] **Step 1: 写失败测试**

`tests/subagent_lifecycle.rs` 追加：
```rust
#[tokio::test]
async fn dispatch_through_the_coordinator_releases_its_gate_slot() {
    let harness = Harness::new().await;
    let subagent = harness.coordinator();
    subagent.dispatch(input("hi"), caller()).await.unwrap();
    assert_eq!(harness.gate().running(&SessionId::from("parent")), 0);
}

#[tokio::test]
async fn a_gate_rejection_does_not_create_a_session() { … }

#[tokio::test]
async fn listing_only_returns_tasks_of_the_asked_parent_session() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test subagent_lifecycle`
Expected: FAIL，`cannot find method coordinator`

- [ ] **Step 3: 实现聚合**

`dispatch`：`definition.resolve` → `dispatch.route_and_gate` → 拿 `(plan, slot)` → 记台账（`Pending`）→ `execution.execute(plan)` → 成功/失败都 `slot.release()`；成功写 `Running`/终态。`terminate`：台账校验 `NotOwner` → `abort` → `dispose` → 任务端口 `stop`（不可用时跳过）→ 状态 `Terminated`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test subagent_lifecycle --test subagent_dispatch`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 聚合子代理五层与派发入口"
```

---

### Task 16: `Agent` 工具（定义、执行体、校验）

**Files:**
- Create: `…/src/tools/mod.rs`
- Create: `…/src/tools/agent_tool.rs`
- Create: `…/tests/tools.rs`

**Interfaces:**
- Consumes: `ToolDefinition::new`、`ToolExecution`、`Subagent`。
- Produces: `pub(crate) const AGENT_TOOL: &str = "Agent"`、`pub fn definition(subagent: Arc<dyn Subagent>) -> Result<ToolDefinition, ToolRuntimeError>`、`pub fn parse(arguments: &Value) -> Result<AgentToolInput, ToolRuntimeError>`、`AgentToolInput { description, prompt, subagent_type: Option<String>, run_in_background: bool, inherit_context: bool, name: Option<String>, team_name: Option<String>, member_name: Option<String> }`。

- [ ] **Step 1: 写失败测试**

`tests/tools.rs`：
```rust
#[test]
fn the_agent_schema_rejects_unknown_fields_and_missing_prompt() {
    let definition = agent_tool::definition(Arc::new(stub_subagent())).unwrap();
    let missing = serde_json::json!({ "description": "x" });
    assert!(definition.validate_input(&missing).is_err());
    let unknown = serde_json::json!({ "description": "x", "prompt": "y", "surprise": 1 });
    assert!(definition.validate_input(&unknown).is_err());
}

#[test]
fn the_agent_tool_is_registered_under_its_contract_name() {
    assert_eq!(agent_tool::definition(Arc::new(stub_subagent())).unwrap().name.as_str(), "Agent");
}

#[tokio::test]
async fn executing_the_tool_dispatches_a_sync_subagent() {
    // 用 FakeToolExecution（tests/support）构造 ToolExecution，断言返回 Produced 且 agent_id 出现在输出
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test tools`
Expected: FAIL，`unresolved import crate::tools::agent_tool`

- [ ] **Step 3: 实现 `agent_tool.rs`**

`input_schema`：`{"type":"object","additionalProperties":false,"required":["description","prompt"],"properties":{...}}`；`with_validate_input(parse)`；executor 内：`execution.prepared().effective_arguments()` → `parse` → `CallerView::from_tool_context(execution.prepared().context())` → `team_name` 有值则走团队派生（T26 接入，本任务先返回 `Denied` 文案 "team dispatch is not assembled yet"），否则 `subagent.dispatch`；输出 `{"agent_id": …, "content": …, "form": …}`；`AgentCoordinationError` → `ToolBodyOutput::Denied { reason, code: Some(error.code()) }`（`AgentCoordinationError::code(&self) -> &'static str` 在契约 crate 补，snake_case 稳定码）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test tools`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 新增 Agent 工具定义与执行体"
```

---

### Task 17: 团队路径、档案层

**Files:**
- Create: `…/src/team/types.rs`
- Create: `…/src/team/archive.rs`
- Create: `…/src/team/mod.rs`（声明模块）
- Create: `…/tests/team_archive.rs`
- Create: `…/tests/unit/team/archive/tests.rs`

**Interfaces:**
- Consumes: `FileSystemService::{resolve,read_text,write_text,stat,list_dir}`、`FsWriteIntent::{ReplaceIfVersion,CreateIfAbsent}`、`core_contracts::CancellationToken`。
- Produces: `TeamPaths { root: PathBuf }`，方法 `team_dir(name) -> PathBuf`、`manifest_path(name) -> PathBuf`、`mailbox_dir(team, recipient) -> PathBuf`、`ensure_root(&self) -> io::Result<()>`（唯一 `std::fs::create_dir_all` 两处之一）、`ensure_mailbox_dir(&self, team, recipient)`；`pub struct ArchiveLayer`、`impl TeamArchive for ArchiveLayer`（`load`/`list`/`save`/`delete`）；`AgentCoordinationError::{Archive, ArchiveCorrupt, TeamNotFound, TeamExists}`。

- [ ] **Step 1: 写失败测试**

`tests/team_archive.rs`：
```rust
#[tokio::test]
async fn a_missing_team_is_distinct_from_a_corrupt_archive() {
    let harness = Harness::new().await;
    assert!(matches!(harness.team.archive().load("nope").await, Err(AgentCoordinationError::TeamNotFound { .. })));
    harness.write_raw("broken", "{not json");
    assert!(matches!(harness.team.archive().load("broken").await, Err(AgentCoordinationError::ArchiveCorrupt { .. })));
}

#[tokio::test]
async fn saving_with_a_stale_revision_is_retried_once_after_merging() { … }

#[tokio::test]
async fn a_failed_write_keeps_the_previous_archive_intact() { … }

#[tokio::test]
async fn the_teams_root_and_mailbox_directories_are_created_on_demand() { … }

#[tokio::test]
async fn listing_reads_every_parseable_archive_and_skips_corrupt_ones_with_a_diagnostic() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test team_archive`
Expected: FAIL，`cannot find type TeamPaths`

- [ ] **Step 3: 实现 `team/types.rs` 与 `archive.rs`**

`TeamPaths::ensure_root`/`ensure_mailbox_dir` 用 `std::fs::create_dir_all`（注释写明"契约无建目录能力，故此处唯一允许"）。`ArchiveLayer`：`load` 先用 `stat` 判存在（不存在 → `TeamNotFound`），再 `read_text` + `serde_json::from_str`（解析失败 → `ArchiveCorrupt`，**不覆盖**）；`save(manifest, expected_revision)`：读当前 → 版本不等于 expected → 重读合并（以调用方传入的 `manifest` 为目标状态，仅把 `revision` 提升到当前 +1）→ 再写一次；写用 `write_text(..., FsWriteIntent::ReplaceIfVersion(current))`。`list` 用 `list_dir` 遍历 `*.json`，损坏项跳过并 `tracing::warn!`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test team_archive`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现团队路径与档案层"
```

---

### Task 18: 消息箱层

**Files:**
- Create: `…/src/team/mailbox.rs`
- Create: `…/tests/team_mailbox.rs`
- Create: `…/tests/unit/team/mailbox/tests.rs`

**Interfaces:**
- Consumes: `StorageService::{append_jsonl,read_jsonl,file_exists}`、`FileSystemService::list_dir`、`SessionMetaService`（游标）。
- Produces: `pub struct MailboxLayer`、`impl Mailbox for MailboxLayer`：`append(team, recipient, sender, entry) -> Result<u64, _>`、`pending(team, recipient, limit) -> Result<Vec<MailboxEntry>, _>`、`mark_read(team, recipient, sender, seq) -> Result<(), _>`；`next_message_id() -> String`、`next_seq` 从文件尾最大 seq+1。

- [ ] **Step 1: 写失败测试**

`tests/team_mailbox.rs`：
```rust
#[tokio::test]
async fn each_sender_writes_only_its_own_file() { … }

#[tokio::test]
async fn pending_merges_senders_and_skips_read_entries() {
    // leader→member 两条、user→member 一条；mark_read(leader, 1) 后 pending 返回 2 条
}

#[tokio::test]
async fn a_corrupt_record_is_reported_not_silently_dropped() {
    harness.write_mailbox_line("team", "explorer", "leader", "{broken");
    let error = harness.mailbox().pending("team", "explorer", 10).await.unwrap_err();
    assert!(matches!(error, AgentCoordinationError::MailboxRead { .. }));
}

#[tokio::test]
async fn a_corrupt_sender_file_does_not_block_other_senders() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test team_mailbox`
Expected: FAIL，`cannot find struct MailboxLayer`

- [ ] **Step 3: 实现 `mailbox.rs`**

文件路径 `TeamPaths::mailbox_dir(team, recipient).join(format!("{sender}.jsonl"))`；`append` 前 `ensure_mailbox_dir`；`seq = max_existing_seq + 1`（读尾部 64 行）；`pending`：`list_dir(mailbox_dir)` 取所有 `*.jsonl`，逐文件读，按 `(timestamp, sender, seq)` 归并，跳过 `seq <= cursor[sender].last_read_seq`；单文件解析失败 → 记 WARN 并继续（但**整目录不可读** → `MailboxRead`）。`mark_read`：读游标（session-meta `mailbox_cursor`，缺省空）→ 更新对应 sender → `set_session_meta`；`NotActive` → `Meta { detail }`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test team_mailbox`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现团队成员消息箱"
```

---

### Task 19: 身份层

**Files:**
- Create: `…/src/team/identity.rs`
- Create: `…/tests/unit/team/identity/tests.rs`

**Interfaces:**
- Produces: `pub struct IdentityLayer`、`impl IdentityResolver`：`resolve(session_id) -> Result<Option<Identity>, _>`、`bind(pointer) -> Result<(), _>`、`unbind(session_id) -> Result<(), _>`；跨校验函数 `fn cross_check(pointer: &MembershipPointer, extras: &BTreeMap<String, serde_json::Value>) -> bool`。

- [ ] **Step 1: 写失败测试**

`tests/unit/team/identity/tests.rs`：
```rust
#[tokio::test]
async fn a_session_without_a_pointer_has_no_identity() { … }

#[tokio::test]
async fn the_pointer_is_the_only_source_of_truth() {
    // meta 写入六键指针 → resolve 返回 Identity；extras 为空也能解析
}

#[tokio::test]
async fn conflicting_extras_mark_the_identity_as_unresolved() {
    // extras 里 member_name 与指针不同 → Ok(None)
}

#[tokio::test]
async fn unbind_removes_the_pointer_key_only() { … }

#[tokio::test]
async fn an_inactive_session_write_is_reported_as_meta_error() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib identity`
Expected: FAIL，`cannot find struct IdentityLayer`

- [ ] **Step 3: 实现 `identity.rs`**

`resolve`：`get_session_meta(session, "codeagent.team", "membership")` → `serde_json::from_value::<MembershipPointer>`；无值 → `Ok(None)`；解析失败 → `Internal`；返回 `Identity`（含 `member_agent_id` 由档案反查，反查失败 → `Internal`）。`bind`：写六键指针。`unbind`：`delete_session_meta_key`。`cross_check`：extras 键 `codeagent.team.name`/`.member`/`.color`/`.role` 与指针逐项比较，任一不一致 → 身份不明（`Ok(None)` + WARN）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib identity`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现团队成员身份层"
```

---

### Task 20: 运行位置层

**Files:**
- Create: `…/src/team/location.rs`
- Create: `…/tests/unit/team/location/tests.rs`

**Interfaces:**
- Produces: `pub struct InProcessLocation`、`impl LocationAdapter for InProcessLocation`（`resolve_location(RuntimeLocation) -> Result<RuntimeBackend, AgentCoordinationError>`）、`TeamSessionState { pub location_degraded: bool, pub color_index: u32 }`。

- [ ] **Step 1: 写失败测试**

`tests/unit/team/location/tests.rs`：
```rust
#[test]
fn auto_always_resolves_in_process_without_flagging_a_degradation() { … }

#[test]
fn an_explicit_tmux_request_is_refused_with_actionable_text() {
    let error = InProcessLocation::default().resolve_location(RuntimeLocation::Tmux).unwrap_err();
    assert!(error.to_string().contains("tmux"));
}

#[test]
fn explicit_iterm2_is_refused_too() { … }

#[test]
fn a_previous_degradation_short_circuits_auto() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib location`
Expected: FAIL，`cannot find struct InProcessLocation`

- [ ] **Step 3: 实现 `location.rs`**

`Auto` → `InProcess`（若会话已 `location_degraded`，直接 `InProcess` 不再探测）；`InProcess` → `InProcess`；`Tmux`/`ITerm2` → `UnsupportedRuntime { location }`（文案给出"需要跨进程成员，本期不可用"）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib location`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现团队运行位置层"
```

---

### Task 21: 成员台账与生命周期层

**Files:**
- Create: `…/src/team/members.rs`
- Create: `…/src/team/lifecycle.rs`
- Create: `…/tests/team_members.rs`
- Create: `…/tests/unit/team/members/tests.rs`

**Interfaces:**
- Consumes: `AgentRuntimeService::{run_agent,wait_submission,status}`、`SessionService::{create_session,open_session}`、`Mailbox`、`IdentityResolver`、`TeamArchive`。
- Produces: `pub struct MemberLedger`（`spawn(round: MemberRound) -> Result<(), _>`、`cancel_all(&self)`、`drain(&self).await`、`running_rounds(team, member) -> u32`、`is_empty()`）、`pub struct MemberRound { team_name, member_name, session_id, submission_id, generation: GenerationCancellation }`、`pub struct LifecycleLayer`、`impl MemberLifecycle for LifecycleLayer`（`spawn(request)`、`mark_idle(member, round)`、`mark_status(member, status)`、`wake_leader(session_id)`）。

- [ ] **Step 1: 写失败测试**

`tests/team_members.rs`：
```rust
#[tokio::test]
async fn spawning_a_member_returns_before_its_first_round_settles() {
    let harness = Harness::new().await;
    let info = harness.team().create_member(member_request("explorer")).await.unwrap();
    assert!(harness.runtime.has_pending_submission(&info.member_agent_id));
    assert_eq!(harness.running_rounds("refactor", "explorer"), 1);
}

#[tokio::test]
async fn a_settled_round_turns_the_member_idle_and_writes_one_report() {
    harness.settle_round("explorer", completed("done")).await;
    // 档案 status = idle，邮箱 leader 收到一条 idle_report，且只收到一条
}

#[tokio::test]
async fn an_idle_leader_is_woken_with_a_steering_run() {
    // 假 runtime status(leader) = Idle → 断言 run_agent 被调用且 steer = Some(true)
}

#[tokio::test]
async fn a_busy_leader_is_not_woken() { … }

#[tokio::test]
async fn draining_the_ledger_cancels_and_joins_every_round() {
    harness.team().drain_member_rounds().await;
    assert_eq!(harness.running_rounds("refactor", "explorer"), 0);
    assert!(!harness.runtime.has_pending_submission(&AgentId::from("member-1")));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test team_members`
Expected: FAIL，`cannot find struct MemberLedger`

- [ ] **Step 3: 实现 `members.rs` 与 `lifecycle.rs`**

`MemberLedger` 用 `tokio::task::JoinSet`（或 `Vec<JoinHandle>` + `CancellationToken`）；每个监控任务：`wait_submission` → 成功 → 写档案 `idle` + 邮箱 `idle_report` + `mark_status` + `wake_leader`；取消 → 记 WARN 并退出。`spawn` 步骤：`create_session(session_id = member_agent_id)` → `identity.bind` → `run_agent`（`interactive: Some(false)`、`extras` 四键 + `source = "team"`、`agent_type = "teammate"`）→ 台账登记。`wake_leader`：`status(leader_session)` 为 `Idle` 且邮箱有未读 → `run_agent(leader_session, steer = Some(true))`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test team_members`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现团队成员台账与后台轮次"
```

---

### Task 22: 存活判定层

**Files:**
- Create: `…/src/team/liveness.rs`
- Create: `…/tests/unit/team/liveness/tests.rs`

**Interfaces:**
- Consumes: `AgentRuntimeService::status`、`AgentSnapshot`、`VisibilityStatus`、`AgentStatus`、`LoopStatus`。
- Produces: `pub struct LivenessLayer`（含 `HeartbeatThresholds`）、`fn derive_phase(snapshot: &AgentSnapshot, last_progress: Option<Instant>, now: Instant) -> MemberPhase`、`fn evaluate(...) -> LivenessReport`。

- [ ] **Step 1: 写失败测试**

`tests/unit/team/liveness/tests.rs`：
```rust
#[test]
fn a_creating_instance_older_than_sixty_seconds_is_spawning_and_stale() { … }

#[test]
fn an_idle_member_is_never_judged_dead() {
    let report = evaluate(idle_snapshot(), None, now(), &thresholds());
    assert!(report.alive);
    assert_eq!(report.phase, MemberPhase::Idle);
}

#[test]
fn a_faulted_instance_is_crashed_immediately() { … }

#[test]
fn fresh_progress_cancels_a_pending_judgement() {
    // last_progress = now - 10s，phase = Querying（阈值 300s）→ alive
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib liveness`
Expected: FAIL，`cannot find function derive_phase`

- [ ] **Step 3: 实现 `liveness.rs`**

`derive_phase`：`AgentStatus::Creating` → `Spawning`；`VisibilityStatus::Busy` + loop 最近阶段（台账记的 `last_stage`）为 `BeforeModel` → `Querying`；`AfterModel(tool_calls>0)` 且无 `TurnEnd` → `ToolRunning`；`Idle` → `Idle`；`Disposing`/已发终止 → `Terminating`；`InstanceFaulted` → `Crashed`。`evaluate`：`crashed` → `alive = false`；其余按阈值与 `last_progress` 年龄比较（单调时钟 `Instant`）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib liveness`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现成员存活判定"
```

---

### Task 23: 关闭与强杀（三处收敛）

**Files:**
- Create: `…/src/team/shutdown.rs`
- Create: `…/tests/unit/team/shutdown/tests.rs`

**Interfaces:**
- Consumes: `MemberLedger`、`Mailbox`、`TeamArchive`、`IdentityResolver`、`AgentRuntimeService::{abort,dispose}`、`TaskRuntimePort::stop`。
- Produces: `pub struct ShutdownCoordinator`：`request_shutdown(team, member) -> Result<MemberOperationResult, _>`、`terminate(team, member) -> Result<MemberOperationResult, _>`、`converge(team, member) -> ConvergenceReport { roster: bool, pointer: bool, task: bool }`。

- [ ] **Step 1: 写失败测试**

`tests/unit/team/shutdown/tests.rs`：
```rust
#[tokio::test]
async fn a_negotiated_close_writes_a_close_request_and_marks_the_member() { … }

#[tokio::test]
async fn a_refused_close_restores_the_running_status_and_reports_the_reason() { … }

#[tokio::test]
async fn a_forced_termination_aborts_then_disposes_then_stops() {
    // 断言调用顺序：abort → dispose → stop（用记录器）
}

#[tokio::test]
async fn a_failed_roster_write_blocks_the_terminated_notice() {
    let report = harness.shutdown().terminate("refactor", "explorer").await.unwrap();
    assert!(!report.convergence.roster);
    assert!(harness.events().terminated().is_empty(), "terminated must not be published");
}

#[tokio::test]
async fn convergence_reports_each_of_the_three_places_independently() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib shutdown`
Expected: FAIL，`cannot find struct ShutdownCoordinator`

- [ ] **Step 3: 实现 `shutdown.rs`**

`request_shutdown`：不在册/已非运行 → 幂等返回当前 status；在册运行中 → 写 `close_request` → 档案 `shutdown_requested`；成员答复由 `MemberLedger` 的 settle 分支读取（`close_rejection` → 档案 `running` + 写 `shutdown_rejected`；接受 → 进入终止路径）。`terminate`：`abort` → `dispose` → 台账取消该成员轮次 → `task.stop`（不可用跳过）→ 三处收敛：名册移除（`save` 带 revision）、`identity.unbind`、任务终态；`roster` 失败 → 不标记 `terminated`。`ConvergenceReport` 三个布尔与失败原因字符串。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib shutdown`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现成员关闭、强杀与三处收敛"
```

---

### Task 24: 审批桥接层

**Files:**
- Create: `…/src/team/approval.rs`
- Create: `…/tests/unit/team/approval/tests.rs`

**Interfaces:**
- Consumes: `PermissionApprovalService`（`codeagent.approval.ask`）、`ManagePermissionApproval::{reply_permission_approval, get_permission_ask}`、`ReplyAsk { request_id, command_id, choice }`、`ReplyChoice::{Once,Always,Reject}`、`IdentityResolver`、`TeamArchive`。
- Produces: `pub struct ApprovalBridgeLayer`、`impl ApprovalBridge for ApprovalBridgeLayer`：`resolve_ask_identity(session_id, agent_id) -> Result<AskIdentity, _>`（`AskIdentity { id: format!("{member}@{team}"), name, color }`）、`reply_ask(request_id, choice) -> Result<(), _>`。

- [ ] **Step 1: 写失败测试**

`tests/unit/team/approval/tests.rs`：
```rust
#[tokio::test]
async fn the_ask_identity_is_worker_at_team() {
    let identity = harness.approval().resolve_ask_identity(&member_session(), &member_agent()).await?;
    assert_eq!(identity.id, "explorer@refactor");
    assert_eq!(identity.color.as_deref(), Some("blue"));
}

#[tokio::test]
async fn a_member_outside_a_team_has_no_ask_identity() { … }

#[tokio::test]
async fn replying_without_the_approval_service_reports_it_unavailable() {
    let error = harness_without_approval().approval().reply_ask("req-1", ReplyChoice::Once).await.unwrap_err();
    assert!(matches!(error, AgentCoordinationError::ApprovalUnavailable));
}

#[tokio::test]
async fn the_bridge_never_decides_by_itself() {
    // 断言 bridge 只发 ReplyAsk，不产生任何 Allow/Deny 语义（用记录器断言只有一个 reply 调用）
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib approval`
Expected: FAIL，`cannot find struct ApprovalBridgeLayer`

- [ ] **Step 3: 实现 `approval.rs`**

`resolve_ask_identity`：`identity.resolve(session)` → 无 → `AgentNotFound`；有 → `AskIdentity { id, name: member_name, color }`。`reply_ask`：服务缺失 → `ApprovalUnavailable`；调用 `reply_permission_approval(ReplyAsk { request_id, command_id: uuid, choice })`；`ReplyChoice::Always` 只在调用方明确传入时使用（桥接不做政策判断，注释写明）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib approval`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现团队审批身份桥接"
```

---

### Task 25: 孤儿回收、静态段与列表/模式

**Files:**
- Create: `…/src/team/recovery.rs`
- Create: `…/src/team/attachments.rs`
- Create: `…/tests/unit/team/recovery/tests.rs`

**Interfaces:**
- Consumes: `TeamArchive::list/delete`、`AgentRuntimeService::status`、`ContextAttachmentsService::register_static_section`。
- Produces: `pub struct OrphanSweeper`（`sweep(current_session, retention_days) -> Result<Vec<String>, _>`：四条件同时成立才删）、`pub fn register_static_section(attachments: &ServiceRef<ContextAttachmentsService>, teams: Arc<dyn AgentTeam>) -> Result<AttachmentSectionHandle, _>`、`TeamCoordinator::list_teams(session)` / `set_member_modes(request)`。

- [ ] **Step 1: 写失败测试**

`tests/unit/team/recovery/tests.rs`：
```rust
#[tokio::test]
async fn only_teams_meeting_all_four_conditions_are_removed() {
    // 可解析 + 非当前会话 + 无活跃成员 + 超过保留期 → 删除
    // 任一不成立 → 保留并记录
}

#[tokio::test]
async fn a_corrupt_archive_is_left_alone() { … }

#[tokio::test]
async fn one_failing_team_does_not_block_the_others() { … }

#[tokio::test]
async fn summaries_exclude_the_leader_from_every_count() {
    // 1 leader + 2 members（1 running 1 idle）→ member_count 2 / running 1 / idle 1
}

#[tokio::test]
async fn a_mode_change_that_is_already_effective_is_not_counted() { … }

#[tokio::test]
async fn an_unknown_member_fails_the_whole_batch() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib recovery`
Expected: FAIL，`cannot find struct OrphanSweeper`

- [ ] **Step 3: 实现三个文件**

`sweep`：`list()` → 逐团队判四条件（`leader_session != current`、`members` 全部 `status == Idle` 且 `status()` 非 `Busy`、`created_at < now - retention`、可解析）→ 删除 `team_dir`（`std::fs::remove_dir_all`，`TeamPaths` 第二处允许点）；单团队失败记 WARN 继续。`attachments.rs`：注册 `"team/{team_name}"` 静态段，求值时按 `AttachmentContext.session_id` 反查身份并生成名册文本；服务缺失 → 返回 `Ok(None)` 由 `apply` 跳过。`list_teams`/`set_member_modes` 在 `TeamCoordinator`（T26 落地，先在本任务写实现并测）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --lib`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 实现孤儿回收、静态段与团队查询"
```

---

### Task 26: `TeamCoordinator` 与团队工具

**Files:**
- Create: `…/src/team/mod.rs`（补齐 `TeamCoordinator`）
- Create: `…/src/tools/team_tools.rs`
- Create: `…/src/tools/message_tool.rs`
- Modify: `…/src/tools/mod.rs`（导出四个定义）
- Modify: `…/tests/tools.rs`

**Interfaces:**
- Produces: `pub struct TeamCoordinator`、`impl AgentTeam for TeamCoordinator`（13 方法）、`TeamPorts` 注入结构、`team_create::definition(team) -> ToolDefinition`、`team_delete::definition(team) -> ToolDefinition`、`send_message::definition(team) -> ToolDefinition`。

- [ ] **Step 1: 写失败测试**

`tests/tools.rs` 追加：
```rust
#[test]
fn every_team_tool_has_a_strict_schema() {
    for definition in [team_create::definition(team()), team_delete::definition(team()), send_message::definition(team())] {
        assert!(definition.validate_input(&serde_json::json!({"unexpected": true})).is_err());
    }
}

#[tokio::test]
async fn creating_a_team_writes_one_archive_and_refuses_a_second_team() {
    // TeamCreate → TeamInfo；再次 TeamCreate 同一会话 → TeamExists
}

#[tokio::test]
async fn disbanding_waits_for_active_members_then_deletes_the_directory() { … }

#[tokio::test]
async fn a_message_to_an_unknown_recipient_is_refused_without_writing() { … }

#[tokio::test]
async fn the_agent_tool_routes_team_arguments_to_member_creation() {
    // Agent 工具带 team_name/member_name → TeamCoordinator::create_member
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test tools`
Expected: FAIL，`cannot find struct TeamCoordinator`

- [ ] **Step 3: 实现 `TeamCoordinator` 与三个工具**

`create_team`：校验会话无团队（档案 `leader_session`）→ `name` 规整与冲突唯一化 → 写档案（revision 0）→ `ensure_root`。`disband_team`：活跃成员 → 最多等 10s、每 500ms 检查；仍活跃 → 返回名单（`Internal { detail }` 文案含成员名）；否则逐成员终止 → 删目录。`create_member`：`MemberLedger::spawn` + 档案追加 + 颜色轮转（8 色）。`send_message`：收件人在册 → `Mailbox::append` → 返回 `SendMessageResult`；不在册 → `MemberNotFound`（不写）。`list_teams`/`get_member_detail`/`set_member_modes`/`resolve_identity`/`restore_team_context`/`cleanup_orphan_teams`/`check_heartbeat` 全部实现（逐方法注释）。三个工具 schema：`TeamCreate { name, description? }`、`TeamDelete { team_name }`、`SendMessage { team_name, recipient, message, sender? }`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test tools`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 聚合团队六层并新增三个团队工具"
```

---

### Task 27: 插件装配与生命周期测试

**Files:**
- Modify: `…/src/plugin.rs`（完整 `apply` + 单个有序 defer）
- Create: `…/src/ports/task_runtime.rs`（`DisabledTaskRuntime`）
- Create: `…/tests/plugin.rs`
- Modify: `…/src/service.rs`

**Interfaces:**
- Produces: `AgentCoordinationPlugin`（`type Config = AgentCoordinationConfig`），`apply` 发布 `AgentCoordinationService`、注册四个工具、注册静态段、登记一个 defer；`pub struct DisabledTaskRuntime`。

- [ ] **Step 1: 写失败测试**

`tests/plugin.rs`：
```rust
#[tokio::test]
async fn mounting_publishes_the_slot_and_registers_four_tools() {
    let harness = Harness::with_cordis().await;
    let service = harness.published_service().expect("published");
    assert_eq!(service.subagent.list_subagents(&SessionId::from("parent")).await.unwrap().len(), 0);
    assert_eq!(harness.tool_names(), vec!["Agent", "SendMessage", "TeamCreate", "TeamDelete"]);
}

#[tokio::test]
async fn disposing_withdraws_the_slot_and_unregisters_the_tools() {
    harness.dispose().await;
    assert!(harness.published_service().is_none());
    assert!(harness.tool_names().is_empty());
}

#[tokio::test]
async fn disposing_cancels_and_joins_running_member_rounds() {
    // 派生成员 → dispose → 断言台账空且 runtime 无 pending submission
}

#[tokio::test]
async fn a_missing_required_service_fails_apply_without_publishing() { … }

#[tokio::test]
async fn team_tools_are_not_registered_when_the_feature_is_off() { … }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p codeagent-plugin-agent-coordination --test plugin`
Expected: FAIL，`apply returned not assembled yet`

- [ ] **Step 3: 实现装配**

`apply`：按 §7.2 顺序执行；`AgentCoordinationConfig` 校验；`context.provide(Arc::new(AgentCoordinationService { subagent, team }))`；工具定义注册（`options.enabled = feature_on`）；`attachments` 在位才注册静态段；`context.defer("agent-coordination", move || async move { ... })` **内**顺序：注销四工具 → `drain_registration` → 台账 `cancel_all` + `drain` → 注销静态段，逐项隔离。
`ports/task_runtime.rs`：`DisabledTaskRuntime`（`is_available` false，其余 `TaskError::Unavailable`）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p codeagent-plugin-agent-coordination --test plugin`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination
git commit -m "[Feature] 完成插件装配与代次清理"
```

---

### Task 28: 门禁、清单与全量校验

**Files:**
- Modify: `scripts/check_ssot_layout.py`
- Modify: `contracts/core-plugins.json`（若 T7 未改）
- Regenerate: `crates/core/contracts/core-plugin-catalog/src/lib.rs`
- Modify: `…/Cargo.toml`（workspace members 若 T7 未改）

**Interfaces:**
- Consumes: T1–T27。
- Produces: 全部门禁通过。

- [ ] **Step 1: 写失败检查（先看现状）**

Run: `python -B scripts/check_ssot_layout.py`
Expected: FAIL，提示 reserved 集合 / expected_count 或 member 目录未声明

- [ ] **Step 2: 补 SSOT 门禁**

`scripts/check_ssot_layout.py`：新增 `AGENT_COORDINATION_DESIGN_ADDITIONS = {"agent_coordination"}`，并入 `ALL_DESIGN_ADDITIONS`；`expected_count` 随之自动 +1（若为常量则改值）；`reserved` 期望数量 7 → 6。

- [ ] **Step 3: 重新生成 catalog 并跑全部门禁**

```bash
python -B scripts/generate_core_plugin_catalog.py
python -B scripts/generate_core_plugin_catalog.py --check
python -B scripts/check_ssot_layout.py
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo check --workspace --all-targets --locked
```
Expected: 全部通过（每条命令退出码 0）

- [ ] **Step 4: 跑全量测试**

Run: `cargo test -p agent-coordination-contracts -p codeagent-plugin-agent-coordination`
Expected: PASS（无失败、无 ignored）

- [ ] **Step 5: 提交**

```bash
git add contracts scripts crates/core/contracts/core-plugin-catalog Cargo.toml Cargo.lock
git commit -m "[Feature] 交付 agent_coordination 插件与门禁清单"
```

---

### Task 29: 子文档同步

**Files:**
- Modify: `docs/execution-and-scheduling/agent_coordination/subagent.md`
- Modify: `docs/execution-and-scheduling/agent_coordination/team.md`

**Interfaces:**
- Consumes: T1–T28 的实际实现。
- Produces: 两份子文档与代码一致。

- [ ] **Step 1: 逐条对照裁定表**

按设计 §9 的 22 条裁定，逐条改文档：契约位置（本仓）、服务名（去 `.v0`）、结构树（去 REST/SSE 职责文件、加入 `tools/`、`members.rs`、`ports/task_runtime.rs`）、`AgentId` 统一、清理用 `drain_registration`、恢复 DTO 领域化、候选来源（进程内台账）、计数器归属、并行工具口归工具运行时、`AgentTeam` 单套签名、六层补签名、membership 六键、三处收敛、成员非阻塞、目录创建、必需依赖、模型别名待落地、实现状态章节（标出本轮已落地/未落地）。

- [ ] **Step 2: 校验文档与代码一致**

Run: `grep -n "drain_execution\|drain_registration\|agent-collaboration-contracts\|\.v0" docs/execution-and-scheduling/agent_coordination/*.md`
Expected: 不再出现 `drain_execution`、`codeagent.agent.coordination.v0`、外部仓契约路径（除"历史/后续"说明）

- [ ] **Step 3: 同步计划与设计文档的状态**

在设计文档 §3/§14 标注"已交付/未交付"清单与最终 commit 范围（若实现偏离设计，回写设计文档，而不是只改代码）。

- [ ] **Step 4: 提交**

```bash
git add docs
git commit -m "[Doc] 同步子代理与团队子文档到实现口径"
```

---

### Task 30: 真实运行冒烟（独立可执行体，不是测试）

**Files:**
- Create: `…/agent-coordination/src/bin/coordination_smoke.rs`
- Modify: `…/agent-coordination/Cargo.toml`（`[[bin]] name = "coordination-smoke"`，`path = "src/bin/coordination_smoke.rs"`）
- Modify: `docs/superpowers/specs/2026-12-07-agent-coordination-plugin-design.md`（G10 验收项）

**Interfaces:**
- Consumes: T1–T29 全部；真实插件 `codeagent-plugin-tool-runtime`、`codeagent-plugin-fs`、`codeagent-plugin-storage`、`codeagent-plugin-subagent-management`；契约级内存实现 `agent_runtime`/`session`/`session-meta`（真实运行时需要模型与真实会话库，冒烟用内存实现替代这两项，其余全部真实）。
- Produces: 可执行体 `coordination-smoke`，退出码 0/非 0，stdout 打印每一步的真实观测值。

- [ ] **Step 1: 写可执行体骨架（先让它编译失败）**

`src/bin/coordination_smoke.rs` 的 `fn main() -> std::process::ExitCode`：
1. 建临时目录作 `teams_root` 与 fs 的 `cwd`；
2. `Runtime::new(...)` 建 Cordis 运行时，按顺序 `mount`：`ToolRuntimeProviderPlugin`（`ToolAuthority::new()`）、`FileSystemPlugin`、`StoragePlugin`、`SubagentManagementPlugin`（指向临时目录里写下的一份 `reviewer.md` 定义）、内存实现的 `AgentRuntimeService`/`SessionService`/`SessionMetaService`；
3. `mount_service::<_, AgentCoordinationService>(AgentCoordinationPlugin, AgentCoordinationConfig { … })`；
4. 依次执行并 `println!` 观测值：`TeamCreate`（团队名 + revision）→ `Agent`（带 `team_name`/`member_name` 派生成员）→ `SendMessage` → `Agent`（同步子代理，无团队参数）→ 读磁盘上的 `team.json` 与 `mailbox/*.jsonl` 并打印大小与条目数；
5. `dispose` 全部 fiber，打印"清理后团队工具是否已注销"；
6. 任一断言不成立返回 `ExitCode::FAILURE`。

- [ ] **Step 2: 跑一次，确认当前失败**

Run: `cargo run -p codeagent-plugin-agent-coordination --bin coordination-smoke`
Expected: 编译失败（`AgentCoordinationPlugin` 的 `Config`/工具名尚未定稿）或运行时失败并打印具体观测值

- [ ] **Step 3: 逐项修通**

按真实运行的失败点修正：工具名与 schema、`AgentCoordinationConfig` 的构造、真实 `FileSystemPlugin`/`StoragePlugin` 的 `Config`、内存 `AgentRuntimeService` 的 `run_agent`/`wait_submission` 行为（`Started` + `Executed(RunReport)`）。**不允许**为了跑通而放宽工具校验或跳过持久化。

- [ ] **Step 4: 再跑一次，确认通过并留存观测输出**

Run: `cargo run -p codeagent-plugin-agent-coordination --bin coordination-smoke`
Expected: 退出码 0，stdout 依次显示：团队创建（revision 0）、成员派生（`member_agent_id` + color + 1 个后台轮次）、消息投递（收件人 + `seq`）、同步子代理（`form = sync`、`content` 非空）、磁盘 `team.json` 存在且 `members` 含该成员、`mailbox/leader/explorer.jsonl` 行数 ≥ 1、dispose 后 `ToolCatalog::lookup("Agent")` 为 `None`。

- [ ] **Step 5: 提交并回写验收口径**

在设计文档 §2 增加 G10：`cargo run -p codeagent-plugin-agent-coordination --bin coordination-smoke` 退出码 0，且上述六类观测值逐项吻合。
```bash
git add crates/core/plugins/execution-and-scheduling/agent-coordination docs/superpowers
git commit -m "[Feature] 新增 Agent 协同真实运行冒烟可执行体"
```

---

## Self-Review

**Spec coverage**：G1→T1–T6；G2→T7/T27；G3→T16/T26/T27；G4→T9–T15；G5→T12/T27；G6→T17–T26；G7→T28；G8→T11/T21/T27/T28；G9→T29；**G10（真实运行冒烟）→T30**。非目标 N1–N11 均无对应任务（符合）。

**类型一致性**：`AgentCoordinationError` 变体名在 T1 定义、后续任务只消费；`DispatchPlan`/`ResolvedDefinition`/`DispatchGate`/`GateSlot`/`MemberLedger`/`TeamPaths`/`ArchiveLayer`/`MailboxLayer`/`IdentityLayer`/`InProcessLocation`/`LifecycleLayer`/`LivenessLayer`/`ShutdownCoordinator`/`ApprovalBridgeLayer`/`OrphanSweeper` 在首次出现的任务定义，后续任务按此引用；`Subagent`/`AgentTeam` 方法名与 T3/T5 完全一致。

**Review Focus 落点**：①→T8；②→T17；③→T18；④→T21/T27；⑤→T16。

**比例**：计划以签名与断言为主，未写实现体；任务边界按"可独立验收"划分。
