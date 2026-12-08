# Agent Runtime 事件改造 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把 agent-runtime 发布的全部进程内事件切换为 `docs/agent-runtime-events.md` 定义的新事件（统一 `agent-runtime/` 前缀、emit 与 waterfall 分类、领域载荷），同步更新所有监听方和 SSE 映射，对外 SSE 事件名和载荷不变。

**Architecture:** 新事件类型和载荷先加到契约仓 `agent-runtime-contracts` 的新模块 `events`，旧事件类型原样保留并标 `deprecated`。本仓 agent-runtime 改为只发布新事件、不再依赖 `core-wire`；bootstrap 用独立的纯函数模块把领域载荷转换成 wire 结构并注册映射；session-controller 改读领域载荷。

**Tech Stack:** Rust 2024、Cordis `cordis-plugin-sdk` / `cordis-rs` 的 `Event`、serde、tokio。

**Spec:** `docs/execution-and-scheduling/agent-runtime-events.md`（编写计划时位于 `docs/agent-runtime-events.md`，实现完成后移入）（随本分支一起提交）。执行每个任务前先读它的第 3、4、5、6、7 节。

## Global Constraints

- 契约仓不改任何已有类型、事件名或字段；只新增，旧类型加 `#[deprecated]`。
- 事件名一律 `agent-runtime/<聚合>.<动作>`，以 spec 4.1、4.2 的表为准，不得增减。
- agent-runtime 的生产代码和测试不得依赖 `core-wire`；wire 结构只出现在 bootstrap 的映射层和 session-controller 自己发布的 `session.status` 里。
- 通知事件 `Output = ()`，发布失败只记 debug 日志；waterfall 的返回值写回运行。
- 状态机迁移在锁内完成、锁外按 spec 6.3 的顺序发布。
- SSE 事件名和载荷保持不变，`session.state_changed` 的最小发射间隔保持不变，`session.idle`、`session.error` 不节流。
- 测试文件布局遵守仓库规则：`src/` 下不放假内测试，单元测试放 `tests/unit/<源码相对路径>/`，用 `#[cfg(test)]` 加 `#[path]` 挂载。
- 不使用 Cordis 已移除的 `lookup_service`、`try_service`、`peek_service`。
- 日志里不写提示词、模型响应、工具入参与输出、文件内容、HTTP 正文和本机绝对路径。
- 提交前运行 `python -B scripts/check_plugin_boundaries.py` 和 `python -B scripts/check_test_layout.py`。
- 本仓提交标题格式 `[Feature] 一句话描述`，正文按 `.gitmessage` 模板；用 `git commit -F <消息文件>` 提交，消息文件放在被忽略的 `tmp/` 下，提交后删除。
- 不得 `git add` 下列属于用户在途工作的文件：`apps/server/tests/model_stream_signals.rs`、`apps/server/tests/model_stream_signals/wire.rs`、`apps/server/tests/model_stream_signals/assistant_message.rs`、`apps/server/logs/`、`CLAUDE.MD`、`nul`。提交时只按路径添加本任务改动的文件。

## 仓库与分支

| 仓库 | 本地路径 | 分支 | 基线 |
|---|---|---|---|
| 契约仓 CodeAgentContracts | `D:\Projects\tmp\CodeAgentContracts-rit`（远端 `origin` = `rit-cac/CodeAgentContracts`） | `feat/agent-runtime-events` | `origin/master` |
| 本仓 CodeAgentCore | `D:\Projects\tmp\CodeAgentCore` | `feat/agent-runtime-events` | 当前 `HEAD`（`master_loopstatus`，含助手消息开始/失败事件两个提交） |

本仓开发期间通过 `.cargo/config.toml` 里临时的 `[patch]` 把契约仓的各个 crate 指向本地检出。契约合入默认分支后，去掉 `[patch]`、刷新 `Cargo.lock`、重新验证并提交（Task 12）。

## 文件结构

**契约仓**

| 文件 | 职责 |
|---|---|
| `crates/agent-runtime-contracts/src/services/execution_and_scheduling/events.rs`（新建） | 18 个通知事件、3 个 waterfall 的类型和全部载荷 |
| `crates/agent-runtime-contracts/src/services/execution_and_scheduling/mod.rs` | 挂载 `events` 模块 |
| `crates/agent-runtime-contracts/src/services/execution_and_scheduling/loop_events.rs` | 只给 5 个旧事件类型加 `#[deprecated]` |
| `crates/agent-runtime-contracts/tests/agent_runtime_events.rs`（新建） | 事件名、类别和载荷的契约测试 |
| `CHANGELOG.md` | 「待发布」下追加条目 |

**本仓**

| 文件 | 职责 |
|---|---|
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/events.rs` | 实例状态机事件的投影与发布 |
| `.../agent-runtime/src/v2/runtime/instance.rs`、`worker.rs`、`state.rs`、`runtime.rs` | 调整发布调用，去掉事件序号 |
| `.../agent-runtime/src/v2/loop_runtime/engine.rs`、`phases.rs`、`handle.rs`、`mod.rs` | 阶段事件和 waterfall 改用新类型；句柄不再发状态通知 |
| `.../agent-runtime/src/v2/loop_runtime/context_assembly_invoke.rs` | 发布上下文组装的开始和结束事件 |
| `.../agent-runtime/src/v2/loop_runtime/llm_request_invoke.rs`、`part_events_invoke.rs` | 发布模型回复的四个事件，载荷改为领域类型 |
| `.../agent-runtime/src/v2/loop_runtime/part_snapshot.rs` | 删除（wire 内容块构造迁到 bootstrap） |
| `.../agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs` | 发布工具调用的开始和结束事件 |
| `.../agent-runtime/Cargo.toml`、根 `Cargo.toml` | 去掉 `core-wire`、`agent-runtime-events` 依赖，移除工作区成员 |
| `crates/core/contracts/agent-runtime-events/`（整目录） | 删除：类型全部被新事件取代，消费方清零 |
| `crates/core/bootstrap/src/service/runtime_events.rs`（新建） | 领域载荷到 wire 结构的纯函数转换 |
| `crates/core/bootstrap/src/service/startup.rs`、`context_events.rs`、`mod.rs` | 注册新映射，去掉旧映射 |
| `crates/core/bootstrap/tests/unit/service/runtime_events/tests.rs`（新建） | 转换单元测试 |
| `crates/core/bootstrap/tests/context_events_stream.rs` | 改用新事件构造输入 |
| `crates/core/plugins/session-controller/src/event.rs` | 改读 `AgentLifecycle`、`AgentStatusChanged` |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_auto.rs` | 更新注释里的旧事件名 |
| `docs/execution-and-scheduling/agent-loop/03-turn-and-phases.md` | 6.3.1 事件表指向新文档 |
| agent-runtime 的 `tests/runtime.rs`、`tests/loop.rs`、`tests/loop_plugin_ctx.rs`、`tests/loop_part_events.rs`、`tests/loop_tool_states.rs`、`tests/support/loop_services.rs`、`tests/unit/v2/runtime/events.rs`、`tests/unit/v2/loop_runtime/handle.rs` | 改用新事件和新断言 |

---

## Part A · 契约仓

### Task 1: 新增事件契约模块

**Files:**
- Create: `crates/agent-runtime-contracts/src/services/execution_and_scheduling/events.rs`
- Modify: `crates/agent-runtime-contracts/src/services/execution_and_scheduling/mod.rs`
- Modify: `crates/agent-runtime-contracts/src/services/execution_and_scheduling/loop_events.rs`
- Test: `crates/agent-runtime-contracts/tests/agent_runtime_events.rs`

**Interfaces:**
- Produces: 模块 `agent_runtime_contracts::services::execution_and_scheduling::events`，只通过这个路径显式导入。事件类型名与 spec 4.1、4.2 的「类型」列一致；载荷类型名与 spec 第 5 节一致。后续所有任务只从这里导入事件。

- [ ] **Step 1: 建分支**

```powershell
cd D:\Projects\tmp\CodeAgentContracts-rit
git fetch origin
git switch -c feat/agent-runtime-events origin/master
```

- [ ] **Step 2: 写事件模块**

新建 `crates/agent-runtime-contracts/src/services/execution_and_scheduling/events.rs`：

```rust
//! agent-runtime 的进程内事件：通知（`Event`，`Output = ()`）和拦截（`Waterfall`）。
//!
//! 事件名统一为 `agent-runtime/<聚合>.<动作>`。载荷只使用领域类型，不依赖传输层；
//! 对外协议需要的结构由消费方从这些载荷转换得到。

use crate::execution_and_scheduling::{
    AgentError, AgentIdentity, AgentState, LoopError, LoopErrorReason, LoopOutcome, RunId,
    StopReason, ToolResult,
};
use crate::execution_and_scheduling::{Continuation, LoopPayload};
use crate::services::execution_and_scheduling::loop_events::{
    LoopContinuationInput, LoopLifecycleHook, LoopPhaseHook, LoopStageNotification,
};
use core_contracts::{SessionId, TurnId};
use cordis_rs::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 定义一个通知事件：监听器只读取事实，返回值被忽略。
macro_rules! notification {
    ($(#[$meta:meta])* $name:ident => $event:literal, $args:ty) => {
        $(#[$meta])*
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = $args;
            type Output = ();
        }
    };
}

/// 定义一个 waterfall：监听器可以修改载荷或做出决策，返回值写回运行。
macro_rules! waterfall {
    ($(#[$meta:meta])* $name:ident => $event:literal, $args:ty, $output:ty) => {
        $(#[$meta])*
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = $args;
            type Output = $output;
        }
    };
}

// ---------- Agent 实例 ----------

/// Agent 生命周期事件的载荷：实例身份、迁移后的完整状态，以及这次迁移涉及的 Run。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLifecycle {
    pub identity: AgentIdentity,
    pub agent_state: AgentState,
    pub run_id: Option<RunId>,
}

notification!(
    /// `agent-runtime/agent.created`：Agent 实例已创建。
    AgentCreatedEvent => "agent-runtime/agent.created", AgentLifecycle
);
notification!(
    /// `agent-runtime/agent.started`：Agent 开始执行一次受理的输入。
    AgentStartedEvent => "agent-runtime/agent.started", AgentLifecycle
);
notification!(
    /// `agent-runtime/agent.aborting`：Agent 受理了中止请求，正在停止。
    AgentAbortingEvent => "agent-runtime/agent.aborting", AgentLifecycle
);
notification!(
    /// `agent-runtime/agent.disposing`：Agent 进入关闭流程，不再受理新输入。
    AgentDisposingEvent => "agent-runtime/agent.disposing", AgentLifecycle
);
notification!(
    /// `agent-runtime/agent.disposed`：Agent 已关闭，worker 已退出。
    AgentDisposedEvent => "agent-runtime/agent.disposed", AgentLifecycle
);
notification!(
    /// `agent-runtime/loop.started`：这次运行的 Loop 开始执行；由实例状态机发布。
    LoopStartedEvent => "agent-runtime/loop.started", AgentLifecycle
);
notification!(
    /// `agent-runtime/loop.aborting`：Loop 收到中止，正在中断；由实例状态机发布。
    LoopAbortingEvent => "agent-runtime/loop.aborting", AgentLifecycle
);

/// `agent-runtime/agent.status_changed` 的载荷。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatusChanged {
    pub identity: AgentIdentity,
    pub status: VisibilityStatus,
}

notification!(
    /// `agent-runtime/agent.status_changed`：Agent 的对外状态变了。
    AgentStatusChangedEvent => "agent-runtime/agent.status_changed", AgentStatusChanged
);

/// `agent-runtime/agent.completed` 的载荷：一次运行结束并给出结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCompleted {
    pub identity: AgentIdentity,
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    pub stop_reason: Option<StopReason>,
    /// 这次运行结束前是否收到过中止请求。结果可能仍然是完成：中止和自然结束同时发生时，
    /// 对外按中止报告，和改造前一致。
    pub abort_requested: bool,
    /// 这次运行中 Loop 记录的错误，按发生顺序排列。
    pub errors: Vec<LoopError>,
    /// 实例级故障；映射对外错误时优先取 `errors`，其中没有错误时才取它。
    pub instance_error: Option<AgentError>,
    /// 结算后的 Agent 状态。
    pub agent_state: AgentState,
}

notification!(
    /// `agent-runtime/agent.completed`：Agent 这次执行结束，结果已确定。名称表示结束，不表示成功。
    AgentCompletedEvent => "agent-runtime/agent.completed", AgentCompleted
);

// ---------- Loop 阶段与 waterfall ----------

notification!(
    /// `agent-runtime/loop.stage`：Loop 推进到一个执行阶段。
    LoopStageEvent => "agent-runtime/loop.stage", LoopStageNotification
);

waterfall!(
    /// `agent-runtime/loop.lifecycle`：Loop 开始前、每轮开始前、每轮结束后、Loop 结束前。
    LoopLifecycleWaterfall => "agent-runtime/loop.lifecycle", LoopLifecycleHook, LoopPayload
);
waterfall!(
    /// `agent-runtime/loop.phase`：每个业务阶段的前置链和后置链。
    LoopPhaseWaterfall => "agent-runtime/loop.phase", LoopPhaseHook, LoopPayload
);
waterfall!(
    /// `agent-runtime/loop.continuation`：轮次结算后询问是否开启下一轮。
    LoopContinuationWaterfall => "agent-runtime/loop.continuation", LoopContinuationInput, Continuation
);

// ---------- 上下文组装 ----------

/// `agent-runtime/loop.context_assembly_started` 的载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextAssemblyStarted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
}

/// 上下文组装的结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextAssemblyOutcome {
    /// 组装成功；`message_count` 是组装得到的上下文里的消息条数，不含系统提示。
    Completed { message_count: usize },
    Failed {
        reason: LoopErrorReason,
        message: String,
    },
}

/// `agent-runtime/loop.context_assembly_completed` 的载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextAssemblyCompleted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub outcome: ContextAssemblyOutcome,
}

notification!(
    /// `agent-runtime/loop.context_assembly_started`：这一轮开始组装模型请求的上下文。
    ContextAssemblyStartedEvent => "agent-runtime/loop.context_assembly_started", ContextAssemblyStarted
);
notification!(
    /// `agent-runtime/loop.context_assembly_completed`：这一轮的上下文组装结束。
    ContextAssemblyCompletedEvent => "agent-runtime/loop.context_assembly_completed", ContextAssemblyCompleted
);

// ---------- 模型回复 ----------

/// `agent-runtime/loop.llm_reply_started` 的载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmReplyStarted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    /// 这条助手消息的标识；同一次回复的所有内容块共用它。
    pub message_id: String,
    pub provider_id: String,
    /// 本次运行没有指定模型时，取模型服务实际解析到的模型。
    pub model_id: String,
    pub mode: String,
}

/// 一次模型回复的结束方式。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LlmReplyOutcome {
    /// 模型流成功结束。
    Completed,
    /// 这次尝试在成功结束前被放弃，已有内容作废。
    Abandoned { reason: String },
    /// 模型流出错、运行被中止，或模型流没有给出结果就结束。
    Failed { error: String },
}

/// `agent-runtime/loop.llm_reply_completed` 的载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmReplyCompleted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub message_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub mode: String,
    /// 这条回复被认定的时间，Unix 纪元起的毫秒数。
    pub created_at_ms: u64,
    pub outcome: LlmReplyOutcome,
}

notification!(
    /// `agent-runtime/loop.llm_reply_started`：模型开始回复，这条助手消息的标识已确定。
    LlmReplyStartedEvent => "agent-runtime/loop.llm_reply_started", LlmReplyStarted
);
notification!(
    /// `agent-runtime/loop.llm_reply_completed`：这次模型回复结束，每次尝试都发布。
    LlmReplyCompletedEvent => "agent-runtime/loop.llm_reply_completed", LlmReplyCompleted
);

/// 收到的一个小块属于内容块的哪一部分。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LlmChunkField {
    Text,
    Thinking,
    /// 工具入参的增量，内容是部分 JSON 文本。
    ToolInput,
}

/// 一个内容块此刻的完整状态。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmBlock {
    pub message_id: String,
    /// 内容块在消息内的标识，形如 `prt_<块索引>`。
    pub part_id: String,
    /// 这个内容块的第一个分片到达的时间，Unix 纪元起的毫秒数。
    pub started_at_ms: u64,
    /// 内容块完成的时间；只开始未完成时为空。
    pub ended_at_ms: Option<u64>,
    pub content: LlmBlockContent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LlmBlockContent {
    Text { text: String },
    Reasoning {
        text: String,
        signature: Option<String>,
    },
    /// 模型输出完一次工具调用时的内容块；`call_id` 与工具调用事件里的标识相同。
    Tool {
        call_id: String,
        tool: String,
        input: Value,
    },
}

/// `agent-runtime/loop.llm_block_received` 的载荷：收到一大块。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmBlockReceived {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub block: LlmBlock,
}

/// `agent-runtime/loop.llm_chunk_received` 的载荷：收到一小块，按顺序拼接可得到内容块的完整内容。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmChunkReceived {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub message_id: String,
    pub part_id: String,
    pub field: LlmChunkField,
    pub chunk: String,
}

notification!(
    /// `agent-runtime/loop.llm_block_received`：收到一个内容块的完整状态。
    LlmBlockReceivedEvent => "agent-runtime/loop.llm_block_received", LlmBlockReceived
);
notification!(
    /// `agent-runtime/loop.llm_chunk_received`：收到内容块的一小块增量。
    LlmChunkReceivedEvent => "agent-runtime/loop.llm_chunk_received", LlmChunkReceived
);

// ---------- 工具调用 ----------

/// 工具调用在模型回复里对应的内容块的位置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockLocation {
    pub message_id: String,
    pub part_id: String,
    pub started_at_ms: u64,
}

/// `agent-runtime/loop.tool_call_started` 的载荷。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCallStarted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    /// 模型给出的工具调用标识。
    pub call_id: String,
    pub tool: String,
    pub input: Value,
    pub block: BlockLocation,
}

/// `agent-runtime/loop.tool_call_completed` 的载荷。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCallCompleted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub call_id: String,
    pub tool: String,
    pub input: Value,
    pub block: BlockLocation,
    pub result: ToolResult,
    /// 这次调用结束的时间，Unix 纪元起的毫秒数。
    pub ended_at_ms: u64,
}

notification!(
    /// `agent-runtime/loop.tool_call_started`：某一个工具调用开始执行，每个调用一条。
    ToolCallStartedEvent => "agent-runtime/loop.tool_call_started", ToolCallStarted
);
notification!(
    /// `agent-runtime/loop.tool_call_completed`：某一个工具调用结束，每个调用一条。
    ToolCallCompletedEvent => "agent-runtime/loop.tool_call_completed", ToolCallCompleted
);
```

derive 以编译通过为准：某个领域类型没有实现 `Copy`、`Eq` 或 `Serialize` 时，只去掉对应的 derive，不改字段。`AgentStatusChanged` 用到了 `VisibilityStatus`，在文件顶部的 `use crate::execution_and_scheduling::{...}` 里补上 `VisibilityStatus`。

在 `mod.rs`（`services/execution_and_scheduling/mod.rs`）加一行，放在 `pub mod loop_events;` 之后。不要把 `events` 的内容 glob 再导出：新旧模块里有同名的 `LoopStageEvent` 和三个 waterfall，glob 再导出后显式导入同名类型会报歧义。

```rust
pub mod events;
```

- [ ] **Step 3: 旧事件类型标 deprecated**

在 `loop_events.rs` 里，给 `LoopStageEvent`、`LoopStatusEvent`、`LoopLifecycleWaterfall`、`LoopPhaseWaterfall`、`LoopContinuationWaterfall` 五个 `pub struct` 的上一行各加一条属性，其余内容不动：

```rust
#[deprecated(note = "use the events module: names now carry the `agent-runtime/` prefix")]
pub struct LoopStageEvent;
```

`LoopStatusEvent` 的 note 写 `use AgentCompletedEvent, LoopAbortingEvent and LoopStartedEvent`。

- [ ] **Step 4: 写契约测试**

新建 `crates/agent-runtime-contracts/tests/agent_runtime_events.rs`：

```rust
//! 新事件契约：事件名、类别和载荷字段。

use agent_runtime_contracts::services::execution_and_scheduling::events::*;
use agent_runtime_contracts::{AgentError, execution_and_scheduling::*};
use cordis_rs::Event;
use core_contracts::{SessionId, TurnId};
use serde_json::json;

const NOTIFICATIONS: [(&str, &str); 18] = [
    (AgentCreatedEvent::NAME, "agent-runtime/agent.created"),
    (AgentStartedEvent::NAME, "agent-runtime/agent.started"),
    (AgentAbortingEvent::NAME, "agent-runtime/agent.aborting"),
    (AgentCompletedEvent::NAME, "agent-runtime/agent.completed"),
    (AgentDisposingEvent::NAME, "agent-runtime/agent.disposing"),
    (AgentDisposedEvent::NAME, "agent-runtime/agent.disposed"),
    (
        AgentStatusChangedEvent::NAME,
        "agent-runtime/agent.status_changed",
    ),
    (LoopStartedEvent::NAME, "agent-runtime/loop.started"),
    (LoopAbortingEvent::NAME, "agent-runtime/loop.aborting"),
    (LoopStageEvent::NAME, "agent-runtime/loop.stage"),
    (
        ContextAssemblyStartedEvent::NAME,
        "agent-runtime/loop.context_assembly_started",
    ),
    (
        ContextAssemblyCompletedEvent::NAME,
        "agent-runtime/loop.context_assembly_completed",
    ),
    (
        LlmReplyStartedEvent::NAME,
        "agent-runtime/loop.llm_reply_started",
    ),
    (
        LlmReplyCompletedEvent::NAME,
        "agent-runtime/loop.llm_reply_completed",
    ),
    (
        LlmBlockReceivedEvent::NAME,
        "agent-runtime/loop.llm_block_received",
    ),
    (
        LlmChunkReceivedEvent::NAME,
        "agent-runtime/loop.llm_chunk_received",
    ),
    (
        ToolCallStartedEvent::NAME,
        "agent-runtime/loop.tool_call_started",
    ),
    (
        ToolCallCompletedEvent::NAME,
        "agent-runtime/loop.tool_call_completed",
    ),
];

#[test]
fn notification_names_carry_the_agent_runtime_prefix() {
    for (actual, expected) in NOTIFICATIONS {
        assert_eq!(actual, expected);
        assert_eq!(expected.split('/').next(), Some("agent-runtime"));
    }
}

#[test]
fn waterfall_names_carry_the_agent_runtime_prefix() {
    assert_eq!(
        LoopLifecycleWaterfall::NAME,
        "agent-runtime/loop.lifecycle"
    );
    assert_eq!(LoopPhaseWaterfall::NAME, "agent-runtime/loop.phase");
    assert_eq!(
        LoopContinuationWaterfall::NAME,
        "agent-runtime/loop.continuation"
    );
}

#[test]
fn agent_completed_payload_round_trips() {
    let payload = AgentCompleted {
        identity: AgentIdentity::default(),
        run_id: RunId::new("run-1"),
        outcome: LoopOutcome::Failed,
        stop_reason: None,
        abort_requested: false,
        errors: Vec::new(),
        instance_error: Some(AgentError::InstanceFaulted),
        agent_state: AgentState::default(),
    };
    let text = serde_json::to_string(&payload).unwrap();
    let decoded: AgentCompleted = serde_json::from_str(&text).unwrap();
    assert_eq!(decoded, payload);
}

#[test]
fn llm_and_tool_payloads_carry_call_and_block_identity() {
    let block = LlmBlock {
        message_id: "msg-1".into(),
        part_id: "prt_0".into(),
        started_at_ms: 10,
        ended_at_ms: Some(20),
        content: LlmBlockContent::Tool {
            call_id: "call-1".into(),
            tool: "read".into(),
            input: json!({ "path": "a" }),
        },
    };
    let completed = ToolCallCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        call_id: "call-1".into(),
        tool: "read".into(),
        input: json!({ "path": "a" }),
        block: BlockLocation {
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            started_at_ms: 10,
        },
        result: ToolResult::Completed("ok".into()),
        ended_at_ms: 20,
    };
    assert_eq!(completed.block.part_id, block.part_id);
    assert_eq!(completed.call_id, "call-1");
}
```

`SessionId`、`TurnId`、`RunId`、`AgentIdentity`、`AgentState` 的构造方式以编译为准：有 `From<&str>` 就用 `from`，有 `new` 就用 `new`，有 `Default` 就用 `default`；只调整构造写法，不改断言。

- [ ] **Step 5: 运行契约测试**

```powershell
cargo test -p agent-runtime-contracts
```

Expected: 全部通过，包括已有的 `agent_runtime_service`、`execution_and_scheduling` 两个测试文件。

- [ ] **Step 6: 更新 CHANGELOG**

在 `CHANGELOG.md` 的「## 待发布」小节末尾追加：

```markdown
- `agent-runtime-contracts` 新增进程内事件模块 `services::execution_and_scheduling::events`：Agent 实例生命周期与对外状态、运行结束、Loop 阶段与三个 waterfall、上下文组装、模型回复（回复开始/结束、内容块完整状态与小块）、工具调用（开始/结束，带 `call_id`）。事件名统一为 `agent-runtime/<聚合>.<动作>`，载荷只使用领域类型。`loop_events` 里的 `LoopStageEvent`、`LoopStatusEvent`、`LoopLifecycleWaterfall`、`LoopPhaseWaterfall`、`LoopContinuationWaterfall` 标记为 deprecated，类型和事件名保持不变。这是纯新增，现有消费方无需改动。
```

- [ ] **Step 7: 提交**

```powershell
git add crates/agent-runtime-contracts/src crates/agent-runtime-contracts/tests/agent_runtime_events.rs CHANGELOG.md
git commit -m "feat(agent-runtime-contracts): add agent-runtime events with domain payloads"
```

## Part B · 本仓

新事件的导入路径统一写作：

```rust
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
```

下文用 `ev::X` 表示新事件类型或载荷类型。`agent-runtime` 的 `Cargo.toml` 已经依赖 `agent-runtime-contracts`，不需要新增依赖。

### Task 2: 建分支并接入本地契约

**Files:**
- Modify（临时，Task 12 还原）: `.cargo/config.toml`

- [ ] **Step 1: 建分支**

```powershell
cd D:\Projects\tmp\CodeAgentCore
git switch -c feat/agent-runtime-events
git status --short
```

Expected: 新分支基于 `687bf9ea`；`docs/agent-runtime-events.md` 仍是未跟踪文件，用户在途的几个文件仍是未提交状态，不要动它们。

- [ ] **Step 2: 生成临时的 `[patch]`**

在仓库根目录执行，把根 `Cargo.toml` 里 `[workspace.dependencies]` 下所有来自契约仓的依赖指向本地检出：

```powershell
$lines = Get-Content -Encoding UTF8 Cargo.toml
$start = ($lines | Select-String -Pattern '^\[workspace\.dependencies\]').LineNumber
$next = ($lines | Select-String -Pattern '^\[' | Where-Object { $_.LineNumber -gt $start } | Select-Object -First 1).LineNumber
$out = '[patch."https://gitcode.com/rit-cac/CodeAgentContracts.git"]'
foreach ($line in $lines[$start..($next - 2)]) {
    if ($line -match '^([a-z0-9-]+)\s*=\s*\{\s*(package\s*=\s*"([a-z0-9-]+)",\s*)?git\s*=\s*"https://gitcode\.com/rit-cac/CodeAgentContracts\.git"') {
        $alias = $Matches[1]
        $crate = if ($Matches[3]) { $Matches[3] } else { $alias }
        $out += "`n$alias = { path = `"D:/Projects/tmp/CodeAgentContracts-rit/crates/$crate`" }"
    }
}
Add-Content -Encoding UTF8 .cargo/config.toml -Value "`n$out"
Get-Content .cargo/config.toml | Select-Object -Last 14
```

Expected: 输出里每个别名一行，路径都在 `D:/Projects/tmp/CodeAgentContracts-rit/crates/` 下。如果某条依赖的写法与上面的正则不同而没有生成，手工补一行。

必须把全部来自契约仓的依赖一起指向本地检出：只替换 `agent-runtime-contracts` 会让 `core-contracts` 等类型出现两个版本，类型对不上。

- [ ] **Step 3: 确认补丁生效、工程可编译**

```powershell
cargo check -p codeagent-plugin-agent-runtime
```

Expected: 编译通过，`Cargo.lock` 被改写为路径依赖。此后到 Task 12 之前，不要使用 `--locked`，也不要提交 `Cargo.lock`。

### Task 3: 实例状态机改发新事件

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/events.rs`
- Modify: `.../src/v2/runtime/instance.rs`（构造函数、`accept_input`、`request_abort`、`begin_shutdown`、`join_worker`、字段 `event_seq`）
- Modify: `.../src/v2/runtime/worker.rs`（`execute_run`、`settle_run`）
- Modify: `.../src/v2/runtime.rs`（去掉 `use agent_runtime_events::*;`）
- Test: `.../tests/unit/v2/runtime/events.rs`
- Test: `.../tests/runtime.rs`（`state_machine_emits_lifecycle_events_through_ctx`、`session_events_are_emitted_through_ctx`）

**Interfaces:**
- Consumes: `ev::AgentLifecycle`、`ev::AgentStatusChanged`、`ev::AgentCompleted` 及对应事件类型（Task 1，含补充的 `AgentAskedEvent`、`AgentRepliedEvent`）。`AgentEvent` 共有 10 个变体：除下面代码里列出的之外，还有 `Asked` 和 `Replied`（等待用户回复与恢复运行），它们同样发布生命周期事件，事件名分别是 `agent-runtime/agent.asked` 和 `agent-runtime/agent.replied`。
- Produces:
  - `events::RuntimeEvent`，三个变体：`Lifecycle { event, agent_state, run_id }`、`StatusChanged(VisibilityStatus)`、`AgentCompleted(ev::AgentCompleted)`。
  - `events::emit(ctx: &PluginRunContext, identity: &AgentIdentity, events: &[RuntimeEvent])`（不再传事件序号）。
  - `events::RunSettlement` 新增 `stop_reason: Option<StopReason>` 和 `agent_state_after: AgentState`。

- [ ] **Step 1: 改写单元测试（先失败）**

把 `tests/unit/v2/runtime/events.rs` 的头部和辅助函数替换为下面的内容，文件里其余测试按表格逐个改写：

```rust
//! 事件投影的纯函数测试：状态变化、结算顺序与载荷。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::events as ev;
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopError, LoopErrorReason};

fn agent_state(status: VisibilityStatus) -> AgentState {
    let mut state = state::new_state();
    state.status = status;
    state
}

fn run() -> RunId {
    RunId::new("instance-1-r1".to_owned())
}

fn names(events: &[RuntimeEvent]) -> Vec<&'static str> {
    use state::AgentEvent;
    events
        .iter()
        .map(|event| match event {
            RuntimeEvent::Lifecycle { event, .. } => match event {
                AgentEvent::Created => ev::AgentCreatedEvent::NAME,
                AgentEvent::Started => ev::AgentStartedEvent::NAME,
                AgentEvent::Asked => ev::AgentAskedEvent::NAME,
                AgentEvent::Replied => ev::AgentRepliedEvent::NAME,
                AgentEvent::Aborted => ev::AgentAbortingEvent::NAME,
                AgentEvent::Disposing => ev::AgentDisposingEvent::NAME,
                AgentEvent::Disposed => ev::AgentDisposedEvent::NAME,
                AgentEvent::LoopStarted => ev::LoopStartedEvent::NAME,
                AgentEvent::LoopAborted => ev::LoopAbortingEvent::NAME,
                AgentEvent::LoopFinished => "<no event>",
            },
            RuntimeEvent::StatusChanged(_) => ev::AgentStatusChangedEvent::NAME,
            RuntimeEvent::AgentCompleted(_) => ev::AgentCompletedEvent::NAME,
        })
        .collect()
}

fn settlement(outcome: LoopOutcome, abort_requested: bool, errors: Vec<LoopError>) -> RunSettlement {
    RunSettlement {
        run_id: run(),
        outcome,
        stop_reason: None,
        abort_requested,
        errors,
        agent_error: None,
        transition: None,
        status_change: Some(StatusChange {
            before: VisibilityStatus::Busy,
            after: VisibilityStatus::Idle,
        }),
        agent_state_after: agent_state(VisibilityStatus::Idle),
    }
}

fn completed(events: &[RuntimeEvent]) -> &ev::AgentCompleted {
    let RuntimeEvent::AgentCompleted(payload) = &events[0] else {
        panic!("first event must be agent.completed");
    };
    payload
}
```

逐个测试的改法：

| 现有测试 | 改为 |
|---|---|
| `status_change_projects_state_and_idle` | 改名 `status_change_projects_one_event`。忙碌到空闲断言 `["agent-runtime/agent.status_changed"]`；忙碌到等待用户操作断言相同的一个事件；状态不变时为空。 |
| `disposed_transition_suppresses_session_events` | 改名 `disposed_transition_emits_only_agent_disposed`，断言 `["agent-runtime/agent.disposed"]`。 |
| `completed_settlement_orders_completed_before_state` | 断言 `["agent-runtime/agent.completed", "agent-runtime/agent.status_changed"]`，并断言 `completed(&events).outcome == LoopOutcome::Completed`。 |
| `stopped_with_errors_emits_completed_then_error` | 改名 `settlement_carries_errors_in_payload`：断言事件名只有上面两个，`completed(&events).errors` 的长度等于传入的错误数，`errors[0].reason` 等于构造时用的原因。 |
| `failed_settlement_uses_failed_reason_and_agent_error` | 改名 `failed_settlement_reports_outcome_and_instance_error`：`agent_error` 为 `Some(AgentError::InstanceFaulted)` 时，断言 `outcome == LoopOutcome::Failed`、`instance_error == Some(AgentError::InstanceFaulted)`。 |
| `aborted_with_errors_also_reports_error` | 断言 `abort_requested == true` 时 `outcome` 保持传入值、`errors` 原样保留在载荷里。 |
| `completed_with_errors_still_emits_error` | 改名 `completed_with_errors_keeps_outcome_and_errors`：`outcome == Completed` 且 `errors` 非空。 |

新增一个测试：

```rust
#[test]
fn finished_loop_transition_emits_no_lifecycle_event() {
    let outcome = TransitionOutcome {
        event: state::AgentEvent::LoopFinished,
        before: VisibilityStatus::Busy,
        agent_state: agent_state(VisibilityStatus::Idle),
        run_id: Some(run()),
    };
    assert_eq!(names(&project_transition(&outcome)), ["<no event>", "agent-runtime/agent.status_changed"]);
}
```

- [ ] **Step 2: 运行，确认编译失败**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib
```

Expected: 编译失败，报 `RuntimeEvent` 没有变体 `Agent`、`SessionStateChanged` 等错误。

- [ ] **Step 3: 改写 `runtime/events.rs`**

删除文件顶部全部 `use core_wire::events::session::{...}` 和 `AtomicU64` 的导入，换成：

```rust
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
```

模块文档改为：

```rust
//! 状态机事件的集中发布：状态机只产出 `AgentEvent`，本模块负责把迁移、对外状态变化和
//! 运行结算投影成 `agent-runtime/agent.*`、`agent-runtime/loop.*` 事件，并通过 `ctx.emit` 发送。
//!
//! 调用方必须已释放实例状态锁；`emit` 会同步分发到其他插件。
```

`TransitionOutcome`、`StatusChange` 保持不变。`RunSettlement` 在 `abort_requested` 之后加 `stop_reason: Option<StopReason>`，在 `status_change` 之后加 `agent_state_after: AgentState`。

用下面的内容替换 `RuntimeEvent`、`emit`、`emit_agent`、`project_settlement` 和 `build_error`（`project_transition`、`project_status_change`、`wire_state` 同步调整，见后）：

```rust
/// 需要发布的事件；构造全部是纯函数，便于单测。
#[derive(Clone, Debug)]
pub(crate) enum RuntimeEvent {
    Lifecycle {
        event: state::AgentEvent,
        agent_state: AgentState,
        run_id: Option<RunId>,
    },
    StatusChanged(VisibilityStatus),
    AgentCompleted(ev::AgentCompleted),
}

/// 发布一组事件。调用方必须已释放状态锁。
pub(crate) fn emit(ctx: &PluginRunContext, identity: &AgentIdentity, events: &[RuntimeEvent]) {
    for event in events {
        // 事件属于通知，不参与调度决策；监听方错误不打断状态机。
        let _ = match event {
            RuntimeEvent::Lifecycle {
                event,
                agent_state,
                run_id,
            } => emit_lifecycle(
                ctx,
                ev::AgentLifecycle {
                    identity: identity.clone(),
                    agent_state: *agent_state,
                    run_id: run_id.clone(),
                },
                *event,
            ),
            RuntimeEvent::StatusChanged(status) => {
                ctx.emit::<ev::AgentStatusChangedEvent>(ev::AgentStatusChanged {
                    identity: identity.clone(),
                    status: *status,
                })
            }
            RuntimeEvent::AgentCompleted(payload) => {
                ctx.emit::<ev::AgentCompletedEvent>(payload.clone())
            }
        };
    }
}

fn emit_lifecycle(ctx: &PluginRunContext, payload: ev::AgentLifecycle, event: state::AgentEvent) -> Result<(), cordis_plugin_sdk::DispatchError> {
    use state::AgentEvent;
    match event {
        AgentEvent::Created => ctx.emit::<ev::AgentCreatedEvent>(payload),
        AgentEvent::Started => ctx.emit::<ev::AgentStartedEvent>(payload),
        AgentEvent::Asked => ctx.emit::<ev::AgentAskedEvent>(payload),
        AgentEvent::Replied => ctx.emit::<ev::AgentRepliedEvent>(payload),
        AgentEvent::Aborted => ctx.emit::<ev::AgentAbortingEvent>(payload),
        AgentEvent::Disposing => ctx.emit::<ev::AgentDisposingEvent>(payload),
        AgentEvent::Disposed => ctx.emit::<ev::AgentDisposedEvent>(payload),
        AgentEvent::LoopStarted => ctx.emit::<ev::LoopStartedEvent>(payload),
        AgentEvent::LoopAborted => ctx.emit::<ev::LoopAbortingEvent>(payload),
        // Loop 结束没有独立事件：这次运行的结束由 agent.completed 报告，并带上结算后的状态。
        AgentEvent::LoopFinished => Ok(()),
    }
}

/// 结算 → `agent.completed` → 状态迁移事件 → 对外状态变化。
pub(crate) fn project_settlement(settlement: &RunSettlement) -> Vec<RuntimeEvent> {
    let mut events = vec![RuntimeEvent::AgentCompleted(ev::AgentCompleted {
        identity: settlement.identity.clone(),
        run_id: settlement.run_id.clone(),
        outcome: settlement.outcome.clone(),
        stop_reason: settlement.stop_reason.clone(),
        abort_requested: settlement.abort_requested,
        errors: settlement.errors.clone(),
        instance_error: settlement.agent_error,
        agent_state: settlement.agent_state_after,
    })];
    if let Some(transition) = &settlement.transition {
        events.extend(project_transition(transition));
    }
    if let Some(change) = &settlement.status_change {
        events.extend(project_status_change(change));
    }
    events
}
```

`project_settlement` 用到了实例身份，所以 `RunSettlement` 再加一个字段 `identity: AgentIdentity`（放在 `run_id` 之前），`settlement()` 测试辅助函数相应补上 `identity: AgentIdentity::default()`。

其余三处：

- `project_transition`：`RuntimeEvent::Agent {...}` 改为 `RuntimeEvent::Lifecycle {...}`；`Disposed` 仍然只返回这一个事件。
- `project_status_change`：返回 `vec![RuntimeEvent::StatusChanged(change.after)]`，不再追加空闲事件。
- 删除 `wire_state` 和 `build_error`，错误到对外格式的转换移到 bootstrap（Task 8）。

- [ ] **Step 4: 调整调用方**

`instance.rs`：

1. 删除字段 `event_seq` 及文档行，删除构造函数里 `event_seq: AtomicU64::new(0),`。构造函数里发布 `agent.created` 的调用改为：

```rust
events::emit(
    &instance.ctx,
    &instance.agent_context.identity,
    &[events::RuntimeEvent::Lifecycle {
        event: created.event,
        agent_state: created_state,
        run_id: None,
    }],
);
```

2. 其余四处的 `events::emit(&self.ctx, &self.event_seq, &self.agent_context.identity, ...)` 去掉第二个参数。

`worker.rs`：

1. `execute_run` 里的 `events::emit(&agent_instance.ctx, &agent_instance.event_seq, ...)` 去掉第二个参数。
2. `settle_run` 在匹配报告之前取停止原因，在 `publish_state` 之后取结算后的状态，并填进结算事实：

```rust
let stop_reason = report
    .as_ref()
    .ok()
    .and_then(|report| report.stop_reason.clone());
```

```rust
let status_change = agent_instance.publish_state(&mut state);
let agent_state_after = state.agent_state;
let settlement = events::RunSettlement {
    identity: agent_instance.agent_context.identity.clone(),
    run_id,
    outcome: loop_outcome,
    stop_reason,
    abort_requested,
    errors: report_errors,
    agent_error: state.fault,
    transition,
    status_change,
    agent_state_after,
};
```

`runtime.rs`：删除 `use agent_runtime_events::*;`。

- [ ] **Step 5: 单元测试通过**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib
```

Expected: 单元测试全部通过。

- [ ] **Step 6: 改集成测试**

`tests/runtime.rs`：

1. 删除 `use agent_runtime_events::*;`，加 `use agent_runtime_contracts::services::execution_and_scheduling::events as ev;`。
2. `state_machine_emits_lifecycle_events_through_ctx`：把 `seen` 的声明、`listen!` 宏和八行调用整体替换为下面的代码。每个监听器记录事件名和一行摘要，摘要用来说明载荷。

```rust
    let seen = Arc::new(Mutex::new(Vec::<(&'static str, String)>::new()));
    let mut guards = Vec::new();
    macro_rules! listen_lifecycle {
        ($event:ty, $name:literal) => {{
            let sink = seen.clone();
            guards.push(
                test_context
                    .ctx
                    .on(Listener::<$event>::sync(move |_, payload: ev::AgentLifecycle| {
                        sink.lock().unwrap().push((
                            $name,
                            format!(
                                "{}|{:?}",
                                payload.identity.session_id,
                                payload.agent_state.agent_status
                            ),
                        ));
                        Ok(())
                    }))
                    .unwrap(),
            );
        }};
    }
    listen_lifecycle!(ev::AgentCreatedEvent, "agent-runtime/agent.created");
    listen_lifecycle!(ev::AgentStartedEvent, "agent-runtime/agent.started");
    listen_lifecycle!(ev::AgentAbortingEvent, "agent-runtime/agent.aborting");
    listen_lifecycle!(ev::AgentDisposingEvent, "agent-runtime/agent.disposing");
    listen_lifecycle!(ev::AgentDisposedEvent, "agent-runtime/agent.disposed");
    listen_lifecycle!(ev::LoopStartedEvent, "agent-runtime/loop.started");
    listen_lifecycle!(ev::LoopAbortingEvent, "agent-runtime/loop.aborting");
    {
        let sink = seen.clone();
        guards.push(
            test_context
                .ctx
                .on(Listener::<ev::AgentCompletedEvent>::sync(
                    move |_, payload: ev::AgentCompleted| {
                        sink.lock().unwrap().push((
                            "agent-runtime/agent.completed",
                            format!("{}|{:?}", payload.run_id, payload.outcome),
                        ));
                        Ok(())
                    },
                ))
                .unwrap(),
        );
    }
```

`take` 闭包保持不变（它只取事件名）。四条断言改为：

| 位置 | 新断言 |
|---|---|
| 等待 Loop 绑定后 | `["agent-runtime/agent.created", "agent-runtime/agent.started", "agent-runtime/loop.started"]` |
| `handle.abort()` 之后 | `["agent-runtime/agent.aborting", "agent-runtime/loop.aborting"]` |
| 等待提交结束之后 | `["agent-runtime/agent.completed"]`，摘要以 `Interrupted` 结尾 |
| `handle.dispose()` 之后 | `["agent-runtime/agent.disposing", "agent-runtime/agent.disposed"]` |
最后一条事件的摘要等于 `"s|Disposed"`：会话标识是 `s`，Agent 状态是已关闭。

3. `session_events_are_emitted_through_ctx` 改名 `run_completion_and_status_are_emitted_through_ctx`，只监听 `ev::AgentCompletedEvent` 和 `ev::AgentStatusChangedEvent`，断言：

```rust
    let recorded = seen.lock().unwrap().clone();
    let names: Vec<&str> = recorded.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(
        names,
        ["agent-runtime/agent.completed", "agent-runtime/agent.status_changed"]
    );
    assert_eq!(recorded[0].2, format!("{run_id}:Completed"));
    assert_eq!(recorded[1].2, "Idle");
    assert_eq!(recorded[1].1.as_deref(), Some("s"));
```

`recorded` 的元素类型为 `(&'static str, Option<String>, String)`；完成事件的 `detail` 用 `format!("{}:{:?}", payload.run_id, payload.outcome)`，状态事件的 `detail` 用 `format!("{:?}", payload.status)`、`session` 用 `Some(payload.identity.session_id.to_string())`。完成事件的 `session` 记 `None`。

- [ ] **Step 6b: 改权限等待的集成测试**

`tests/permission_wait.rs` 订阅了旧的 `AgentAskedEvent`、`AgentRepliedEvent`。把导入改为 `ev` 下的同名类型；断言里的 `"agent/asked"`、`"agent/replied"` 改为 `"agent-runtime/agent.asked"`、`"agent-runtime/agent.replied"`；载荷字段仍从 `payload.identity`、`payload.agent_state` 读取。把这个文件加进 Step 8 的 `git add` 列表。

- [ ] **Step 7: 运行集成测试**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test runtime --test permission_wait
```

Expected: 全部通过。

- [ ] **Step 8: 提交**

提交消息文件 `tmp/commit-msg.txt`：

```
[Feature] agent-runtime 实例状态机改发 agent-runtime 前缀的领域事件

# 自测与验证
- *类型：* [ ] Bug [x] Feature [ ] Doc [ ] Other:
- *验证方式：* [x] 单元测试  [x] 集成测试  [ ] 本地联调/手工验证  [ ] 无需代码测试
- *覆盖场景：* 实例创建、启动、中止、结算、关闭各场景的事件名与顺序；结算载荷的结果、停止原因和错误列表
- *异常/边界检查：* Loop 结束迁移不再产生独立事件；实例故障时 agent.completed 带 instance_error
- *潜在影响与风险：* 旧事件不再由状态机发布，bootstrap 的 SSE 映射在后续任务中切换
- *验证截图：*

# 关联信息
- *Refs / Closes：*
```

```powershell
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/runtime/events.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/runtime.rs
git commit -F tmp/commit-msg.txt
Remove-Item tmp/commit-msg.txt
```

### Task 4: Loop 阶段事件与 waterfall 改名，句柄不再发状态通知

**Files:**
- Modify: `.../agent-runtime/src/v2/loop_runtime/mod.rs`
- Modify: `.../agent-runtime/src/v2/loop_runtime/handle.rs`
- Modify: `crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_auto.rs`、`.../tests/codeagent_compact_auto.rs`（订阅切换到新事件）
- Test: `.../agent-runtime/tests/loop.rs`、`tests/loop_plugin_ctx.rs`、`tests/support/loop_services.rs`
- Delete: `.../agent-runtime/tests/unit/v2/loop_runtime/handle.rs` 里的两个状态通知测试和 `TransitionGate`

**Interfaces:**
- Produces: `codeagent_plugin_agent_runtime::v2::loop_runtime` 继续导出同名类型 `LoopStageEvent`、`LoopLifecycleWaterfall`、`LoopPhaseWaterfall`、`LoopContinuationWaterfall`，但它们来自契约仓的 `events` 模块。`LoopStatusEvent`、`LoopStatusNotification` 不再导出。

- [ ] **Step 1: 写失败的测试**

`tests/loop.rs` 里订阅 `LoopStatusEvent` 的两处（约第 225 行和第 248 行）删除对应的监听器和断言。在订阅 `LoopStageEvent` 的第一个测试（约第 35 行）里，把记录的内容加上事件名：

```rust
    ctx.on::<LoopStageEvent>(Listener::sync(move |_, notice| {
        seen.lock().unwrap().push((LoopStageEvent::NAME, notice.stage.clone()));
        Ok(())
    }))
```

并在该测试已有断言之后加：

```rust
    assert_eq!(LoopStageEvent::NAME, "agent-runtime/loop.stage");
    assert_eq!(LoopLifecycleWaterfall::NAME, "agent-runtime/loop.lifecycle");
    assert_eq!(LoopPhaseWaterfall::NAME, "agent-runtime/loop.phase");
    assert_eq!(LoopContinuationWaterfall::NAME, "agent-runtime/loop.continuation");
```

`tests/loop_plugin_ctx.rs` 和 `tests/support/loop_services.rs` 的 `use` 列表里去掉 `LoopStageNotification` 以外没有变化；它们仍然从 `codeagent_plugin_agent_runtime::v2::loop_runtime` 导入这些类型，不需要改路径。

- [ ] **Step 2: 运行，确认失败**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop
```

Expected: 断言事件名的几行失败（旧名字是 `agent-runtime/loop-stage` 等）。

- [ ] **Step 3: 切换导入**

`loop_runtime/mod.rs` 里替换导出：

```rust
pub use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
    LoopStageNotification,
};
pub use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopLifecycleWaterfall, LoopPhaseWaterfall, LoopStageEvent,
};
```

`engine.rs`、`phases.rs` 通过 `super::{...}` 使用这些类型，源码不用改。

`compact_auto.rs`（`session-management/src/plugin/codeagent/compact_auto.rs`）：它按类型订阅阶段事件，运行时从本任务起只发布新的阶段事件，所以订阅必须一起切换。把导入

```rust
use agent_runtime_contracts::services::execution_and_scheduling::LoopStageEvent;
```

改为

```rust
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopStageEvent;
```

文件第 1 行注释里的 `agent-runtime/loop-stage` 改为 `agent-runtime/loop.stage`。`tests/codeagent_compact_auto.rs` 里手工发布旧 `LoopStageEvent` 的地方同样改为从 `events` 模块导入并发布新事件，断言不变。

- [ ] **Step 4: 句柄去掉状态通知**

`handle.rs`：

1. 删除导入里的 `LoopStatusEvent, LoopStatusNotification`。
2. `Control` 删除字段 `pending`、`dispatching`，构造处相应删除。
3. 删除 `transition_gate` 字段、`with_transition_gate` 方法及其 `#[cfg(test)]`。
4. 删除 `enqueue`、`drain`、`emit_status` 三个方法。
5. `run()` 里 `Self::enqueue(&mut control, LoopStatus::Idle, LoopStatus::Running);` 和后面的 `self.drain();` 删除，只保留状态改为 `LoopStatus::Running`。
6. `abort()` 里保持原有的返回值判定（已完成、已在停止、接受），删除 `Self::enqueue(...)` 和 `if dispatch { self.drain(); }`，接受时把 `control.status` 改为 `LoopStatus::Interrupting`。`self.drain()` 的删除带来的是：状态改写必须在同一把控制锁内完成。
7. `execute()` 末尾 `if Self::enqueue(&mut self.control.lock().unwrap(), running, LoopStatus::Idle) { self.drain(); }` 删除；`finish_report` 里的 `let running = self.finish_report(ctx);` 及 `running` 变量删除。`finish_report` 仍然把状态写回 `LoopStatus::Idle`。
8. 删除字段文档里与「通知」「派发」有关的注释，模块文档改为：

```rust
//! 管理单个 Run 的执行、取消、状态查询和报告结算。
//!
//! 句柄只维护自己的瞬时状态，不发布事件：Agent 和 Loop 的状态变化由实例状态机通知。
```

删除单元测试文件 `tests/unit/v2/loop_runtime/handle.rs` 里的 `observe_status`、`ORDERED_TRANSITIONS`、`TransitionGate` 和两个 `ut_abort_*` 测试，以及 `handle.rs` 顶部的 `#[cfg(test)] #[path = ...] mod tests;`。如果文件里还有其他测试，只删这几项。这两个测试验证的「中止先登记、通知后发出」现在由实例层保证：迁移在状态锁内按顺序登记、锁外按登记顺序发布，`tests/runtime.rs` 的中止断言（Task 3）覆盖它。

- [ ] **Step 5: 运行测试**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop --test loop_plugin_ctx
cargo test --manifest-path crates/core/plugins/context-management/session-management/Cargo.toml --test codeagent_compact_auto
```

Expected: 通过。

- [ ] **Step 6: 提交**

提交消息：

```
[Feature] Loop 阶段事件与 waterfall 使用 agent-runtime 前缀，句柄不再发布状态通知

# 自测与验证
- *类型：* [ ] Bug [x] Feature [ ] Doc [ ] Other:
- *验证方式：* [x] 单元测试  [x] 集成测试  [ ] 本地联调/手工验证  [ ] 无需代码测试
- *覆盖场景：* Loop 阶段事件和三个 waterfall 的事件名；阶段通知的内容不变
- *异常/边界检查：* 中止时状态改写仍在控制锁内完成
- *潜在影响与风险：* LoopStatusEvent 不再发布，生产代码没有它的订阅者
- *验证截图：*

# 关联信息
- *Refs / Closes：*
```

```powershell
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_plugin_ctx.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/support/loop_services.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/handle.rs crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_auto.rs crates/core/plugins/context-management/session-management/src/codeagent/compact_auto/compact_auto.rs crates/core/plugins/context-management/session-management/tests/codeagent_compact_auto.rs
git commit -F tmp/commit-msg.txt
Remove-Item tmp/commit-msg.txt
```

之后的每个提交都按这个方式：先把消息写入 `tmp/commit-msg.txt`，`git commit -F tmp/commit-msg.txt`，再删除消息文件。「验证方式」「覆盖场景」「异常/边界检查」「潜在影响与风险」按上面给出的内容填写。

### Task 5: 上下文组装的开始和结束事件

**Files:**
- Modify: `.../agent-runtime/src/v2/loop_runtime/context_assembly_invoke.rs`
- Test: `.../agent-runtime/tests/loop_plugin_ctx.rs`

**Interfaces:**
- Produces: `LoopEngine::context_assembly` 在业务调用前后发布 `ev::ContextAssemblyStartedEvent` 和 `ev::ContextAssemblyCompletedEvent`。没有 `plugin_ctx` 时两者都不发布。

- [ ] **Step 1: 写失败的测试**

在 `tests/loop_plugin_ctx.rs` 末尾追加：

```rust
/// 上下文组装的业务调用有开始和结束事件，结束事件带组装出的消息条数。
#[tokio::test]
async fn context_assembly_publishes_started_and_completed() {
    let (_runtime, plugin_ctx) =
        loop_services::model_context(model_with(final_answer_stream())).await;
    let seen = Arc::new(Mutex::new(Vec::<(&'static str, String)>::new()));
    {
        let sink = seen.clone();
        plugin_ctx
            .on(Listener::<ContextAssemblyStartedEvent>::sync(move |_, payload| {
                sink.lock()
                    .unwrap()
                    .push((ContextAssemblyStartedEvent::NAME, payload.turn_id.to_string()));
                Ok(())
            }))
            .unwrap();
    }
    {
        let sink = seen.clone();
        plugin_ctx
            .on(Listener::<ContextAssemblyCompletedEvent>::sync(
                move |_, payload| {
                    let detail = match payload.outcome {
                        ContextAssemblyOutcome::Completed { message_count } => {
                            format!("{}:{}", payload.turn_id, message_count)
                        }
                        ContextAssemblyOutcome::Failed { reason, .. } => {
                            format!("{}:{:?}", payload.turn_id, reason)
                        }
                    };
                    sink.lock()
                        .unwrap()
                        .push((ContextAssemblyCompletedEvent::NAME, detail));
                    Ok(())
                },
            ))
            .unwrap();
    }
    let report = run_with_plugin_ctx(plugin_ctx).await;

    let seen = seen.lock().unwrap().clone();
    let names: Vec<&str> = seen.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "agent-runtime/loop.context_assembly_started",
            "agent-runtime/loop.context_assembly_completed",
        ]
    );
    assert_eq!(seen[0].1, seen[1].1.split(':').next().unwrap());
    assert!(seen[1].1.ends_with(":1"), "one user message is assembled");
    assert_eq!(report.outcome, LoopOutcome::Completed);
}
```

`model_with(final_answer_stream())` 和 `run_with_plugin_ctx(plugin_ctx)` 是这个文件里已有的构造模型和运行一次的辅助函数，按文件里现有的名字调用；如果现有的辅助函数签名不同，用文件里已有的方式构造一次「只有一轮、模型直接给出最终回答」的运行。

- [ ] **Step 2: 运行，确认失败**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_plugin_ctx context_assembly_publishes
```

Expected: 编译失败，找不到 `ContextAssemblyStartedEvent`。

- [ ] **Step 3: 实现**

`context_assembly_invoke.rs`：把现有的 `context_assembly` 改名为 `assemble_context`，签名改为 `async fn assemble_context(&self, ctx: &mut LoopContext) -> Result<usize, (LoopErrorReason, String)>`，函数体不变，只在最后把 `Ok(())` 改成返回组装出的消息条数：

```rust
        let message_count = ctx
            .current_turn
            .request
            .as_ref()
            .map_or(0, |request| request.messages.len());
        Ok(message_count)
```

在它前面加新的 `context_assembly`：

```rust
    /// 上下文组装的业务调用：前后各发布一条通知，结束通知带组装结果或失败原因。
    pub(super) async fn context_assembly(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<(), (LoopErrorReason, String)> {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return self.assemble_context(ctx).await;
        };
        let started = ev::ContextAssemblyStarted {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.input.run_id.clone(),
            turn_id: ctx.current_turn.summary.turn_id.clone(),
        };
        let session_id = started.session_id.clone();
        let run_id = started.run_id.clone();
        let turn_id = started.turn_id.clone();
        let emitted = plugin_ctx.emit::<ev::ContextAssemblyStartedEvent>(started);
        Self::report_emit_failure("loop.context_assembly_started", emitted);
        let result = self.assemble_context(ctx).await;
        let outcome = match &result {
            Ok(message_count) => ev::ContextAssemblyOutcome::Completed {
                message_count: *message_count,
            },
            Err((reason, message)) => ev::ContextAssemblyOutcome::Failed {
                reason: *reason,
                message: message.clone(),
            },
        };
        let emitted = plugin_ctx.emit::<ev::ContextAssemblyCompletedEvent>(
            ev::ContextAssemblyCompleted {
                session_id,
                run_id,
                turn_id,
                outcome,
            },
        );
        Self::report_emit_failure("loop.context_assembly_completed", emitted);
        result.map(|_| ())
    }

    /// 通知事件发布失败只记一条调试日志。
    fn report_emit_failure(
        event: &'static str,
        emitted: Result<(), cordis_plugin_sdk::DispatchError>,
    ) {
        if let Err(error) = emitted {
            tracing::debug!(
                target: super::LOG_TARGET,
                event,
                error = ?error,
                "runtime_event_emit_failed"
            );
        }
    }
```

文件顶部加 `use agent_runtime_contracts::services::execution_and_scheduling::events as ev;`。`LoopErrorReason` 需要是 `Copy`：它已有 `Copy`（`LoopError` 的构造处按值传递过），若编译报错则改为 `reason.clone()`。

- [ ] **Step 4: 运行测试**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_plugin_ctx
```

Expected: 全部通过，包括新增的一条。

- [ ] **Step 5: 提交**

提交标题：`[Feature] 上下文组装发布开始和结束事件`。验证方式勾选单元测试、集成测试；覆盖场景写「每轮上下文组装的开始、成功结束和消息条数」；异常检查写「没有宿主上下文时不发布」。

### Task 6: 模型回复事件改用领域载荷

**Files:**
- Rename: `.../agent-runtime/src/v2/loop_runtime/part_events_invoke.rs` → `reply_events_invoke.rs`
- Delete: `.../agent-runtime/src/v2/loop_runtime/part_snapshot.rs`
- Modify: `.../agent-runtime/src/v2/loop_runtime/mod.rs`、`llm_request_invoke.rs`、`session_append_invoke.rs`（导入 `now_ms` 的位置）、`context.rs`
- Test: `.../agent-runtime/tests/loop_part_events.rs`、`tests/loop_session_append.rs`

**Interfaces:**
- Produces（`loop_runtime` 内部）:
  - `ReplyModel { provider_id, model_id, mode }`（不变）
  - `ReplyEventEmitter::new(plugin_ctx, session_id: SessionId, run_id: RunId, turn_id: TurnId, model: ReplyModel)`
  - `ReplyEventEmitter::{on_chunk, message_id, take_tool_blocks, complete, fail}`
  - `pub(super) fn now_ms() -> u64`（从 `part_snapshot.rs` 迁来）

- [ ] **Step 1: 重命名并写失败的测试**

```powershell
git mv crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/part_events_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/reply_events_invoke.rs
```

`tests/loop_part_events.rs`：删除 `use agent_runtime_events::*` 和对 `core_wire` 的导入，改为：

```rust
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LlmBlock, LlmBlockContent, LlmChunkField, LlmReplyOutcome,
};
```

把 `Seen`、`listen`、`tool_status`、`listen_created_and_updated` 替换为下面的一组监听器。`listen` 返回 `Arc<Mutex<Seen>>`，四个监听器各自克隆这把 `Arc`。

```rust
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LlmBlockContent, LlmBlockReceivedEvent, LlmChunkField, LlmChunkReceivedEvent,
    LlmReplyCompletedEvent, LlmReplyOutcome, LlmReplyStartedEvent,
};

/// 按发布顺序记录模型回复的四个事件。
#[derive(Clone, Default)]
struct Seen {
    /// (消息标识, 提供方, 模型, 模式)
    started: Vec<(String, String, String, String)>,
    /// (消息标识, 结果名, 失败原因或放弃原因)
    completed: Vec<(String, &'static str, String)>,
    /// (消息标识, 内容块标识, 内容种类)
    blocks: Vec<(String, String, &'static str)>,
    /// (内容块标识, 字段)
    chunks: Vec<(String, LlmChunkField)>,
}

fn block_kind(content: &LlmBlockContent) -> &'static str {
    match content {
        LlmBlockContent::Text { .. } => "Text",
        LlmBlockContent::Reasoning { .. } => "Reasoning",
        LlmBlockContent::Tool { .. } => "Tool",
    }
}

fn outcome_name(outcome: &LlmReplyOutcome) -> &'static str {
    match outcome {
        LlmReplyOutcome::Completed => "Completed",
        LlmReplyOutcome::Abandoned { .. } => "Abandoned",
        LlmReplyOutcome::Failed { .. } => "Failed",
    }
}

fn listen(ctx: &cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    {
        let sink = seen.clone();
        ctx.on::<LlmReplyStartedEvent>(Listener::sync(move |_, payload| {
            sink.lock().unwrap().started.push((
                payload.message_id,
                payload.provider_id,
                payload.model_id,
                payload.mode,
            ));
            Ok(())
        }))
        .unwrap();
    }
    {
        let sink = seen.clone();
        ctx.on::<LlmReplyCompletedEvent>(Listener::sync(move |_, payload| {
            let detail = match &payload.outcome {
                LlmReplyOutcome::Failed { error } => error.clone(),
                LlmReplyOutcome::Abandoned { reason } => reason.clone(),
                LlmReplyOutcome::Completed => String::new(),
            };
            sink.lock().unwrap().completed.push((
                payload.message_id,
                outcome_name(&payload.outcome),
                detail,
            ));
            Ok(())
        }))
        .unwrap();
    }
    {
        let sink = seen.clone();
        ctx.on::<LlmBlockReceivedEvent>(Listener::sync(move |_, payload| {
            sink.lock().unwrap().blocks.push((
                payload.block.message_id,
                payload.block.part_id.clone(),
                block_kind(&payload.block.content),
            ));
            Ok(())
        }))
        .unwrap();
    }
    {
        let sink = seen.clone();
        ctx.on::<LlmChunkReceivedEvent>(Listener::sync(move |_, payload| {
            sink.lock()
                .unwrap()
                .chunks
                .push((payload.part_id, payload.field));
            Ok(())
        }))
        .unwrap();
    }
    seen
}
```

`failing_listeners` 用同样的四个事件类型，监听器返回 `Err`。

各测试的断言翻译：

| 测试 | 新断言 |
|---|---|
| `response_start_announces_the_assistant_message_once` | `started.len() == 1`；`completed` 只有一条，结果为 `"Completed"` |
| `assistant_message_start_carries_the_configured_model_and_mode` | `started[0]` 的后三个字段等于配置的提供方、模型和模式 |
| `each_retry_attempt_announces_its_own_assistant_message` | `started` 有两条，两个消息标识不同；`completed` 有两条 |
| `a_retried_attempt_ends_with_a_failure_notification` | 改名 `a_retried_attempt_ends_as_abandoned`：`completed` 的结果依次为 `["Abandoned", "Completed"]` |
| `a_failed_attempt_ends_with_a_failure_notification` | 改名 `a_failed_attempt_ends_as_failed`：`completed` 只有一条，结果 `"Failed"`，错误说明非空 |
| `text_block_publishes_start_deltas_and_completion` | `blocks` 里 `prt_0` 有两条，种类都是 `"Text"`；`chunks` 的条数等于增量数，字段都是 `LlmChunkField::Text` |
| `a_block_that_arrives_complete_publishes_one_snapshot` | `blocks` 里 `prt_0` 只有一条 |
| `reasoning_and_tool_blocks_publish_their_own_events` | `blocks` 依次包含一条 `"Reasoning"` 和一条 `"Tool"`；工具块的 `call_id` 等于模型给出的调用标识 |
| `blocks_without_a_start_marker_share_one_message_id` | `blocks` 的消息标识全部相同，且等于 `started[0].0` |
| `failing_listeners_do_not_interrupt_the_model_request` | 监听器返回 `Err`，运行仍正常结束；断言不变 |

- [ ] **Step 2: 运行，确认失败**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_part_events
```

Expected: 编译失败，找不到新的事件类型。

- [ ] **Step 3: 重写发布器**

`reply_events_invoke.rs` 的模块文档：

```rust
//! 把模型流的分片转换成模型回复事件并发布：`loop.llm_reply_started`、
//! `loop.llm_block_received`、`loop.llm_chunk_received` 和 `loop.llm_reply_completed`。
//!
//! 响应开始时先发布回复开始事件，之后同一次回复的内容块事件都归到这条消息上。每次尝试
//! 结束时都发布回复结束事件，载荷说明是成功完成、被放弃还是失败：被自动重试取代的尝试
//! 以被放弃结束，模型流出错和运行被中止以失败结束。
//!
//! 模型流只在响应开始时给出一个开始标记，没有逐块的开始标记，所以每个内容块按下面的
//! 顺序产生事件：
//!
//! - 正文块或推理块的第一个小块到达时，先发布这个内容块的完整状态（文字为空）。
//! - 每个增量分片各发布一个小块事件。
//! - 完成分片到达时，发布该内容块的完整状态。
//!
//! 事件属于通知，发布失败只记录日志，不打断模型请求。
```

导入：

```rust
use super::LOG_TARGET;
use agent_runtime_contracts::execution_and_scheduling::events as ev;
use agent_runtime_contracts::execution_and_scheduling::RunId;
use core_contracts::{SessionId, TurnId};
use cordis_plugin_sdk::PluginRunContext;
use model_access_contracts::inference::{BlockHeader, Chunk, ContentBlock, ReasoningDelta};
use std::collections::BTreeMap;
```

`ReplyModel` 不变。结构体和对外方法：

```rust
/// 一次 Run 内的模型回复事件发布器：认定助手消息，按内容块发布事件，并在尝试结束时收尾。
pub(super) struct ReplyEventEmitter<'a> {
    plugin_ctx: &'a PluginRunContext,
    session_id: SessionId,
    run_id: RunId,
    turn_id: TurnId,
    /// 当前这次模型回复的消息标识；这次回复里的所有内容块共用。
    message_id: String,
    /// 当前这次尝试的标识；流给出新的尝试标识时采用新的消息标识。
    attempt: Option<u32>,
    /// 已经开始的内容块及其开始时间（Unix 纪元起的毫秒数）。
    started_blocks: BTreeMap<u32, u64>,
    /// 当前这条回复是否已经发布过开始事件。
    announced: bool,
    /// 当前这次尝试是否已经发布过结束事件。
    finished: bool,
    /// 当前这次尝试没有完成的原因；没有记录时由收尾处给出默认说明。
    failure: Option<String>,
    /// 认定这条回复时使用的模型和时刻，结束事件原样带出。
    announced_model_id: String,
    announced_at_ms: u64,
    model: ReplyModel,
    /// 本轮每个工具调用对应的模型回复内容块的位置。
    tool_blocks: BTreeMap<String, ev::BlockLocation>,
}

impl<'a> ReplyEventEmitter<'a> {
    pub(super) fn new(
        plugin_ctx: &'a PluginRunContext,
        session_id: SessionId,
        run_id: RunId,
        turn_id: TurnId,
        model: ReplyModel,
    ) -> Self {
        Self {
            plugin_ctx,
            session_id,
            run_id,
            turn_id,
            message_id: String::new(),
            attempt: None,
            started_blocks: BTreeMap::new(),
            tool_blocks: BTreeMap::new(),
            announced: false,
            finished: false,
            failure: None,
            announced_model_id: String::new(),
            announced_at_ms: 0,
            model,
        }
    }

    /// 本次模型回复成功结束。
    pub(super) fn complete(&mut self) {
        self.finish(ev::LlmReplyOutcome::Completed);
    }

    /// 记录当前这次尝试没有完成的原因，结束事件里带给订阅方。
    pub(super) fn fail(&mut self, error: &str) {
        self.failure = Some(error.to_owned());
    }

    /// 取走本轮记录的工具调用位置，供工具执行阶段发布调用事件。
    pub(super) fn take_tool_blocks(&mut self) -> BTreeMap<String, ev::BlockLocation> {
        std::mem::take(&mut self.tool_blocks)
    }

    pub(super) fn message_id(&self) -> &str {
        &self.message_id
    }
```

`on_chunk`、`begin_response`、`announce_started`、`ensure_message_id`、`begin_block`、`complete_block`、`identity` 的控制流程不变，按下面替换其中发布事件的部分：

```rust
    fn begin_response(&mut self, header: &BlockHeader) {
        if self.attempt == Some(header.attempt_id) {
            return;
        }
        // 上一次尝试到此为止：它没有等到成功结束，以被放弃收尾。
        self.finish(ev::LlmReplyOutcome::Abandoned {
            reason: "model attempt was replaced by a retry".to_owned(),
        });
        self.attempt = Some(header.attempt_id);
        self.message_id = header.message_id.clone().unwrap_or_default();
        self.finished = false;
        self.failure = None;
        self.started_blocks.clear();
        self.announce_started(header.resolved_model_id.as_str());
    }

    /// 结束当前这次尝试并发布回复结束事件。发布器被释放时也会调用，所以模型流出错、
    /// 运行被中止和提前返回都不会漏发。
    fn finish(&mut self, outcome: ev::LlmReplyOutcome) {
        if !std::mem::take(&mut self.announced) || self.finished {
            return;
        }
        self.finished = true;
        let outcome = match (outcome, self.failure.take()) {
            (ev::LlmReplyOutcome::Failed { error }, Some(recorded)) => {
                ev::LlmReplyOutcome::Failed { error: recorded }
            }
            (outcome, _) => outcome,
        };
        let emitted = self
            .plugin_ctx
            .emit::<ev::LlmReplyCompletedEvent>(ev::LlmReplyCompleted {
                session_id: self.session_id.clone(),
                run_id: self.run_id.clone(),
                turn_id: self.turn_id.clone(),
                message_id: self.message_id.clone(),
                provider_id: self.model.provider_id.clone(),
                model_id: self.announced_model_id.clone(),
                mode: self.model.mode.clone(),
                created_at_ms: self.announced_at_ms,
                outcome,
            });
        self.report_failure("loop.llm_reply_completed", emitted);
    }

    /// 发布一个内容块的完整状态。
    fn emit_block(
        &self,
        block_index: u32,
        started_at_ms: u64,
        ended_at_ms: Option<u64>,
        content: ev::LlmBlockContent,
    ) {
        let emitted = self
            .plugin_ctx
            .emit::<ev::LlmBlockReceivedEvent>(ev::LlmBlockReceived {
                session_id: self.session_id.clone(),
                run_id: self.run_id.clone(),
                turn_id: self.turn_id.clone(),
                block: ev::LlmBlock {
                    message_id: self.message_id.clone(),
                    part_id: part_id(block_index),
                    started_at_ms,
                    ended_at_ms,
                    content,
                },
            });
        self.report_failure("loop.llm_block_received", emitted);
    }

    /// 发布一个小块；`field` 说明它属于内容块的哪一部分。
    fn emit_chunk(&self, block_index: u32, field: ev::LlmChunkField, chunk: &str) {
        let emitted = self
            .plugin_ctx
            .emit::<ev::LlmChunkReceivedEvent>(ev::LlmChunkReceived {
                session_id: self.session_id.clone(),
                run_id: self.run_id.clone(),
                turn_id: self.turn_id.clone(),
                message_id: self.message_id.clone(),
                part_id: part_id(block_index),
                field,
                chunk: chunk.to_owned(),
            });
        self.report_failure("loop.llm_chunk_received", emitted);
    }
```

`announce_started` 发布 `ev::LlmReplyStartedEvent`，载荷 `ev::LlmReplyStarted { session_id, run_id, turn_id, message_id, provider_id, model_id, mode }`，`model_id` 仍按「配置了就用配置的，否则用模型服务解析到的」决定。

`on_chunk`：

```rust
    pub(super) fn on_chunk(&mut self, chunk: &Chunk) {
        match chunk {
            Chunk::BlockStart(header) => self.begin_response(header),
            Chunk::TextDelta { block_index, text } => {
                let (started_at_ms, just_started) = self.begin_block(*block_index);
                if just_started {
                    self.emit_block(*block_index, started_at_ms, None, text_content(""));
                }
                self.emit_chunk(*block_index, ev::LlmChunkField::Text, text);
            }
            Chunk::ReasoningDelta { block_index, delta } => {
                let ReasoningDelta::Thinking { text, .. } = delta;
                let (started_at_ms, just_started) = self.begin_block(*block_index);
                if just_started {
                    self.emit_block(*block_index, started_at_ms, None, reasoning_content("", None));
                }
                self.emit_chunk(*block_index, ev::LlmChunkField::Thinking, text);
            }
            Chunk::ToolCallDelta { block_index, delta } => {
                let (..) = self.begin_block(*block_index);
                self.emit_chunk(*block_index, ev::LlmChunkField::ToolInput, &delta.partial_json);
            }
            Chunk::BlockCompleted { block_index, block } => {
                self.complete_block(*block_index, block);
            }
            _ => {}
        }
    }
```

`begin_block` 改为返回 `(started_at_ms, just_started)`，不再构造 `PartIdentity`；内部仍调用 `self.announce_started("")`。`complete_block`：

```rust
    fn complete_block(&mut self, block_index: u32, block: &ContentBlock) {
        let (started_at_ms, _) = self.begin_block(block_index);
        let ended_at_ms = now_ms();
        if let ContentBlock::ToolUse { id, .. } = block {
            self.tool_blocks.insert(
                id.clone(),
                ev::BlockLocation {
                    message_id: self.message_id.clone(),
                    part_id: part_id(block_index),
                    started_at_ms,
                },
            );
        }
        if let Some(content) = completed_content(block) {
            self.emit_block(block_index, started_at_ms, Some(ended_at_ms), content);
        }
    }
```

文件末尾的自由函数：

```rust
fn part_id(block_index: u32) -> String {
    format!("prt_{block_index}")
}

/// 正文块开始时的状态：文字为空。
fn text_content(text: &str) -> ev::LlmBlockContent {
    ev::LlmBlockContent::Text { text: text.to_owned() }
}

/// 推理块的状态：文字、模型给出的签名（放进载荷的 `signature`）。
fn reasoning_content(thinking: &str, signature: Option<&str>) -> ev::LlmBlockContent {
    ev::LlmBlockContent::Reasoning {
        text: thinking.to_owned(),
        signature: signature.map(str::to_owned),
    }
}

/// 按内容块的种类构造完成时的状态；只有正文、推理和工具调用有内容块事件。
fn completed_content(block: &ContentBlock) -> Option<ev::LlmBlockContent> {
    match block {
        ContentBlock::Text { text, .. } => Some(text_content(text)),
        ContentBlock::Thinking { thinking, signature } => {
            Some(reasoning_content(thinking, signature.as_deref()))
        }
        ContentBlock::ToolUse { id, name, input, .. } => Some(ev::LlmBlockContent::Tool {
            call_id: id.clone(),
            tool: name.clone(),
            input: input.clone(),
        }),
        _ => None,
    }
}

impl Drop for ReplyEventEmitter<'_> {
    fn drop(&mut self) {
        self.finish(ev::LlmReplyOutcome::Failed {
            error: "model attempt ended before the reply completed".to_owned(),
        });
    }
}

/// 当前时间，Unix 纪元起的毫秒数；系统时间早于纪元时为 0。
pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 回复标识的分配序号；与事件无关，只在适配器没给出消息标识时使用。
static MESSAGE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 分配一个新的回复标识，形如 `msg_<毫秒>_<序号>`。
fn next_message_id() -> String {
    use std::sync::atomic::Ordering;
    let sequence = MESSAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
    format!("msg_{}_{sequence}", now_ms())
}
```

`report_failure` 保留，日志里的 `event` 字段换成新事件名。删除 `EVENT_SEQUENCE`、`next_event_id`、`emit_part_updated`、`completed_part`、`PartIdentity` 的使用。

- [ ] **Step 4: 调整调用方**

`loop_runtime/mod.rs`：`mod part_events_invoke;` 改为 `mod reply_events_invoke;`，删除 `mod part_snapshot;`。

`context.rs`：字段 `tool_parts` 的类型改为 `BTreeMap<String, ev::BlockLocation>`，文档改为「本轮每个工具调用对应的模型回复内容块的位置；工具调用事件用它定位内容块」。文件顶部加 `use agent_runtime_contracts::services::execution_and_scheduling::events as ev;`，删除对 `part_events_invoke::ToolPartLocation` 的导入。初始化 `tool_parts: BTreeMap::new()` 不变。这个类型改动必须和本任务在一起：单独改它会让 `ctx.tool_parts = parts.take_tool_parts()` 无法编译。

`git rm crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/part_snapshot.rs`。

`llm_request_invoke.rs`：

```rust
use super::reply_events_invoke::{ReplyEventEmitter, ReplyModel};
```

构造发布器：

```rust
                let mut parts = ReplyEventEmitter::new(
                    plugin_ctx,
                    ctx.input.session_id.clone(),
                    ctx.input.run_id.clone(),
                    ctx.current_turn.summary.turn_id.clone(),
                    reply_model(&ctx.input),
                );
```

`Chunk::Finish(Ok(reply))` 分支里 `parts.settle();` 改为 `parts.complete();`。`parts.fail(...)` 的两处调用不变。

`session_append_invoke.rs`：如果它从 `part_snapshot` 导入了 `now_ms`，改为 `use super::reply_events_invoke::now_ms;`。

- [ ] **Step 5: 运行测试**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_part_events --test loop_session_append
```

Expected: 全部通过。

- [ ] **Step 6: 提交**

提交标题：`[Feature] 模型回复事件改为领域载荷并每次尝试都发布结束事件`。验证方式勾选单元测试、集成测试；覆盖场景写「回复开始、内容块完整状态与小块、回复结束的三种结果」；异常检查写「自动重试、模型流出错、发布失败不打断模型请求」；风险写「内容块载荷不再使用 wire 结构，SSE 映射在后续任务中切换」。

### Task 7: 工具调用的开始和结束事件

**Files:**
- Modify: `.../agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs`
- Test: `.../agent-runtime/tests/loop_tool_states.rs`、`tests/unit/v2/loop_runtime/tool_execution_invoke.rs`

**Interfaces:**
- Produces: `BatchRuntime` 新增带默认实现的方法 `fn started(&self, _ctx: &LoopContext, _index: usize) {}`；`LoopEngine` 实现它和原有的 `settle`，分别发布 `ev::ToolCallStartedEvent` 和 `ev::ToolCallCompletedEvent`。

- [ ] **Step 1: 写失败的集成测试**

`tests/loop_tool_states.rs`：把监听内容块状态的 `listen_tool_states`、`status_name`、`count_tool_states`、`tool_states` 替换为：

```rust
/// 按发布顺序记录工具调用的开始和结束。
#[derive(Default, Clone)]
struct SeenToolCalls {
    started: Vec<String>,
    completed: Vec<(String, &'static str)>,
}

fn result_name(result: &ToolResult) -> &'static str {
    match result {
        ToolResult::Completed(_) => "Completed",
        ToolResult::Failed(_) => "Failed",
        ToolResult::Rejected(_) => "Rejected",
        ToolResult::Cancelled => "Cancelled",
        ToolResult::Skipped => "Skipped",
        ToolResult::OutcomeUnknown => "OutcomeUnknown",
    }
}

fn listen_tool_states(ctx: &cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<SeenToolCalls>> {
    let seen = Arc::new(Mutex::new(SeenToolCalls::default()));
    {
        let sink = seen.clone();
        ctx.on::<ToolCallStartedEvent>(Listener::sync(move |_, payload| {
            sink.lock().unwrap().started.push(payload.call_id);
            Ok(())
        }))
        .unwrap();
    }
    {
        let sink = seen.clone();
        ctx.on::<ToolCallCompletedEvent>(Listener::sync(move |_, payload| {
            sink.lock()
                .unwrap()
                .completed
                .push((payload.call_id, result_name(&payload.result)));
            Ok(())
        }))
        .unwrap();
    }
    seen
}
```

导入 `use agent_runtime_contracts::services::execution_and_scheduling::events::{ToolCallCompletedEvent, ToolCallStartedEvent};`。三个测试的断言改为：

| 测试 | 新断言 |
|---|---|
| `sdv_calls_that_finish_publish_a_completed_state` | 改名 `sdv_calls_that_finish_publish_start_and_completed`：`started` 等于模型给出的调用标识；`completed` 每个标识一条，结果都是 `"Completed"` |
| `sdv_calls_rejected_during_preparation_publish_an_error_state` | 改名 `sdv_calls_rejected_during_preparation_publish_completed_only`：`started` 为空；`completed` 的结果都是 `"Rejected"` |
| `sdv_calls_cancelled_before_they_run_publish_an_error_state` | 改名 `sdv_calls_cancelled_before_they_run_publish_completed_only`：`started` 为空；`completed` 的结果都是 `"Cancelled"` |

新增一条：

```rust
/// 每个工具调用各有一条开始和一条结束事件，都带模型给出的调用标识。
#[tokio::test]
async fn sdv_each_call_has_its_own_start_and_completion() {
    let calls = [("call-a", "tool_a"), ("call-b", "tool_b")];
    let (seen, _report) = engine_with_two_calls(&calls).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.started, ["call-a", "call-b"]);
    assert_eq!(
        seen.completed,
        [("call-a".to_owned(), "Completed"), ("call-b".to_owned(), "Completed")]
    );
}
```

`engine_with_two_calls` 沿用 `engine_with_tool_states` 的装配方式：两个工具调用、模型在工具结果之后给出最终回答。

- [ ] **Step 2: 运行，确认失败**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_states
```

Expected: 编译失败，找不到 `ToolCallStartedEvent`。

- [ ] **Step 3: 实现**

`tool_execution_invoke.rs` 导入改为：

```rust
use super::{
    LoopContext, LoopEngine,
    session_append_invoke::{append_tool_results, session_service},
    tool_batch::{BatchMode, PreparedSlot, ResultSlots, batch_mode},
};
use agent_runtime_contracts::execution_and_scheduling::events as ev;
use agent_runtime_contracts::execution_and_scheduling::{LoopErrorReason, ToolResult};
use model_access_contracts::inference::ContentBlock;
use std::{future::Future, pin::Pin};
use tool_execution_contracts::ToolPreparedCall;
```

删除 `publish_tool_state` 整个方法。在 `impl LoopEngine` 里加：

```rust
    /// 这次调用对应的模型回复内容块的位置；模型输出调用时记录。
    fn tool_call_site<'a>(&self, ctx: &'a LoopContext, index: usize) -> Option<(ToolCallRef<'a>, ev::BlockLocation)> {
        let call = tool_call_at(ctx, index)?;
        let block = ctx.tool_parts.get(call.id).cloned()?;
        Some((call, block))
    }

    /// 一个工具调用即将交给工具运行时：发布开始事件。
    fn notify_tool_started(&self, ctx: &LoopContext, index: usize) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let Some((call, block)) = self.tool_call_site(ctx, index) else {
            return;
        };
        let emitted = plugin_ctx.emit::<ev::ToolCallStartedEvent>(ev::ToolCallStarted {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.input.run_id.clone(),
            turn_id: ctx.current_turn.summary.turn_id.clone(),
            call_id: call.id.to_owned(),
            tool: call.name.to_owned(),
            input: call.input.clone(),
            block,
        });
        Self::report_emit_failure("loop.tool_call_started", emitted);
    }

    /// 一个工具调用有了结果：发布结束事件，载荷带结果和结束时间。
    fn notify_tool_completed(&self, ctx: &LoopContext, index: usize, result: &ToolResult) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let Some((call, block)) = self.tool_call_site(ctx, index) else {
            return;
        };
        let emitted = plugin_ctx.emit::<ev::ToolCallCompletedEvent>(ev::ToolCallCompleted {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.input.run_id.clone(),
            turn_id: ctx.current_turn.summary.turn_id.clone(),
            call_id: call.id.to_owned(),
            tool: call.name.to_owned(),
            input: call.input.clone(),
            block,
            result: result.clone(),
            ended_at_ms: super::reply_events_invoke::now_ms(),
        });
        Self::report_emit_failure("loop.tool_call_completed", emitted);
    }

    /// 通知事件发布失败只记一条调试日志。
    fn report_emit_failure(
        event: &'static str,
        emitted: Result<(), cordis_plugin_sdk::DispatchError>,
    ) {
        if let Err(error) = emitted {
            tracing::debug!(
                target: super::LOG_TARGET,
                event,
                error = ?error,
                "runtime_event_emit_failed"
            );
        }
    }
```

`report_emit_failure` 与 Task 5 里的是同一个函数：两处只保留一份。如果 Task 5 已经在 `context_assembly_invoke.rs` 里加了它，把那一处移到 `engine.rs` 的 `impl LoopEngine` 里，两个文件都通过 `Self::report_emit_failure` 调用。

`BatchRuntime` trait 加默认方法，`LoopEngine` 的 `settle` 改为调用新方法：

```rust
    /// 一个调用即将执行。真实的工具运行时在这里发布开始事件。
    fn started(&self, _ctx: &LoopContext, _index: usize) {}
```

```rust
    fn settle(&self, ctx: &LoopContext, index: usize, result: &ToolResult) {
        self.notify_tool_completed(ctx, index, result);
    }
```

`run_one`：

```rust
        let PreparedSlot::Runnable { call, .. } = slot else {
            return;
        };
        if !self.ctx.is_cancelled() {
            self.runtime.started(self.ctx, index);
        }
        let result = self.invoke_or_cancel(call.clone()).await;
        self.record(slots, index, result);
```

`run_parallel`：结束事件在各自返回时发布，不等同批的其他调用；写入槽位仍在整批返回后进行。

```rust
        let ctx: &LoopContext = self.ctx;
        let runtime = &self.runtime;
        let executed: Vec<(usize, ToolResult)> = futures_util::future::join_all(
            running.into_iter().map(|(index, call)| async move {
                if !ctx.is_cancelled() {
                    runtime.started(ctx, index);
                }
                let result = runtime.invoke(call).await;
                runtime.settle(ctx, index, &result);
                (index, result)
            }),
        )
        .await;
        for (index, result) in executed {
            slots.put(index, result);
        }
```

`invoke_or_cancel` 里的取消等待逻辑要保留：并行路径不再经过 `invoke_or_cancel`，把它的 `tokio::select!` 搬进上面的 async 块：

```rust
                let mut invoke = runtime.invoke(call);
                let result = tokio::select! {
                    biased;
                    result = &mut invoke => result,
                    () = ctx.cancelled() => ToolResult::Cancelled,
                };
```

模块文档里「同时执行的调用在整批都返回后按调用顺序发布」一句改为「同时执行的调用在各自返回时发布结束事件，结果仍按调用顺序写入会话」。

- [ ] **Step 4: 写并行时序的单元测试**

在 `tests/unit/v2/loop_runtime/tool_execution_invoke.rs` 里，用该文件已有的 `BatchRuntime` 替身的构造方式实现一个替身：第一个调用的 `invoke` 等待一个 `Notify`，第二个调用立即返回；`settle` 把下标记进一个共享的 `Vec`。测试里运行一批两个调用，等第二个调用的结束通知到达后再释放第一个，断言记录到的结束顺序是 `[1, 0]`。

```rust
/// 并行调用互不等待：后发起的调用先返回时，它的结束事件先发出。
#[tokio::test]
async fn ut_parallel_call_completes_without_waiting_for_sibling() {
    // 替身：index 0 的 invoke 等 gate；index 1 立即完成。settle 记录下标并唤醒 waiter。
    let released = Arc::new(tokio::sync::Notify::new());
    let (ctx, engine) = two_call_context(/* 按本文件已有辅助函数构造 */);
    let runner = BatchRunner { runtime: &engine, ctx: &mut ctx };
    let settle = engine.settle_log();
    let batch = runner.run_batch();
    tokio::pin!(batch);
    engine.second_settled().notified().await;
    assert_eq!(*settle.lock().unwrap(), [1]);
    released.notify_one();
    let results = batch.await;
    assert_eq!(*settle.lock().unwrap(), [1, 0]);
    assert_eq!(results.len(), 2);
}
```

`two_call_context`、`settle_log`、`second_settled` 是测试内替身的辅助方法，按该文件已有替身（`prepare` 返回 `PreparedSlot::Runnable`，`invoke` 返回_boxed future_）的写法实现。如果 `ctx.cancelled()` 需要真实的取消令牌，沿用该文件已有测试的构造方式。

- [ ] **Step 5: 运行测试**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_states
cargo test -p codeagent-plugin-agent-runtime --lib tool_execution_invoke
```

Expected: 全部通过。

- [ ] **Step 6: 提交**

提交标题：`[Feature] 工具调用发布开始和结束事件，结束事件在各自返回时发出`。验证方式勾选单元测试、集成测试；覆盖场景写「正常执行、准备时被拒绝、执行前被取消、并行调用各自的开始与结束」；异常检查写「没有开始执行就结束的调用只有结束事件」；风险写「工具最终状态不再通过内容块事件发布」。


### Task 8: SSE 映射改从领域载荷转换

**Files:**
- Create: `crates/core/bootstrap/src/service/runtime_events.rs`
- Modify: `crates/core/bootstrap/src/service.rs`（声明模块）、`crates/core/bootstrap/src/service/startup.rs`、`crates/core/bootstrap/src/service/context_events.rs`
- Modify: `crates/core/bootstrap/Cargo.toml`
- Test: `crates/core/bootstrap/tests/unit/service/runtime_events/tests.rs`（新建）、`crates/core/bootstrap/tests/context_events_stream.rs`

**Interfaces:**
- Consumes: Task 1 的事件类型和载荷。
- Produces（模块 `crate::service::runtime_events`，全部是纯函数）:

```rust
pub(crate) fn session_state_changed(payload: &ev::AgentStatusChanged) -> EventSessionStateChangedProperties;
pub(crate) fn session_idle(payload: &ev::AgentStatusChanged) -> Option<EventSessionIdleProperties>;
pub(crate) fn session_completed(payload: &ev::AgentCompleted) -> EventSessionCompletedProperties;
pub(crate) fn session_error(payload: &ev::AgentCompleted) -> Option<EventSessionErrorProperties>;
pub(crate) fn reply_started_info(payload: &ev::LlmReplyStarted, parent_id: Option<&str>) -> serde_json::Value;
pub(crate) fn reply_failed_info(payload: &ev::LlmReplyCompleted, parent_id: Option<&str>) -> Option<serde_json::Value>;
pub(crate) fn part_updated(payload: &ev::LlmBlockReceived) -> Option<EventMessagePartUpdatedProperties>;
pub(crate) fn part_delta(payload: &ev::LlmChunkReceived) -> EventMessagePartDeltaProperties;
pub(crate) fn tool_call_part_updated(payload: &ev::ToolCallCompleted) -> Option<EventMessagePartUpdatedProperties>;
```

- [ ] **Step 1: 写失败的单元测试**

新建 `crates/core/bootstrap/tests/unit/service/runtime_events/tests.rs`：

```rust
//! 领域事件到 wire 结构的转换：对外事件名和载荷与改造前一致。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::events as ev;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentState, LoopError, LoopOutcome, RunId, ToolResult, VisibilityStatus,
};
use core_contracts::{SessionId, TurnId};
use core_wire::events::message::Part;
use core_wire::events::session::EventSessionStateChangedPropertiesState;
use serde_json::json;

fn completed(outcome: LoopOutcome, abort_requested: bool) -> ev::AgentCompleted {
    ev::AgentCompleted {
        identity: AgentIdentity::default(),
        run_id: RunId::new("run-1"),
        outcome,
        stop_reason: None,
        abort_requested,
        errors: Vec::new(),
        instance_error: None,
        agent_state: AgentState::default(),
    }
}

fn status(status: VisibilityStatus) -> ev::AgentStatusChanged {
    ev::AgentStatusChanged {
        identity: AgentIdentity::default(),
        status,
    }
}

fn block(content: ev::LlmBlockContent) -> ev::LlmBlockReceived {
    ev::LlmBlockReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        block: ev::LlmBlock {
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            started_at_ms: 10,
            ended_at_ms: Some(20),
            content,
        },
    }
}

#[test]
fn busy_is_reported_as_running_and_idle_also_yields_session_idle() {
    let changed = session_state_changed(&status(VisibilityStatus::Busy));
    assert_eq!(changed.session_id, "s");
    assert!(matches!(
        changed.state,
        EventSessionStateChangedPropertiesState::Running
    ));
    assert!(session_idle(&status(VisibilityStatus::Busy)).is_none());

    let changed = session_state_changed(&status(VisibilityStatus::Idle));
    assert!(matches!(
        changed.state,
        EventSessionStateChangedPropertiesState::Idle
    ));
    let idle = session_idle(&status(VisibilityStatus::Idle)).unwrap();
    assert_eq!(idle.session_id, "s");
    assert!(idle.running_subagents.is_none());
}

#[test]
fn run_outcome_maps_to_the_completion_reason() {
    let reason = |payload: &ev::AgentCompleted| {
        serde_json::to_value(session_completed(payload).reason).unwrap()
    };
    assert_eq!(reason(&completed(LoopOutcome::Completed, false)), json!("completed"));
    assert_eq!(reason(&completed(LoopOutcome::Failed, false)), json!("failed"));
    assert_eq!(reason(&completed(LoopOutcome::Interrupted, false)), json!("aborted"));
    assert_eq!(reason(&completed(LoopOutcome::Completed, true)), json!("aborted"));
}

#[test]
fn errors_are_reported_as_session_error() {
    assert!(session_error(&completed(LoopOutcome::Failed, false)).is_none());

    let mut payload = completed(LoopOutcome::Failed, false);
    payload.errors.push(LoopError {
        turn_id: Some(TurnId::from("t")),
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::HandlerFailed,
        message: "boom".into(),
        retryable: false,
    });
    let error = session_error(&payload).unwrap();
    assert_eq!(error.session_id.as_deref(), Some("s"));
    let text = serde_json::to_string(&error).unwrap();
    assert!(text.contains("boom"), "{text}");
    assert!(text.contains("t"), "{text}");
}

#[test]
fn only_abandoned_or_failed_replies_carry_a_failed_message_update() {
    let mut payload = ev::LlmReplyCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        provider_id: "p".into(),
        model_id: "m".into(),
        mode: String::new(),
        created_at_ms: 10,
        outcome: ev::LlmReplyOutcome::Completed,
    };
    assert!(reply_failed_info(&payload, None).is_none());

    payload.outcome = ev::LlmReplyOutcome::Failed {
        error: "stream failed".into(),
    };
    let info = reply_failed_info(&payload, Some("parent")).unwrap();
    assert_eq!(info["id"], "msg-1");
    assert_eq!(info["finish"], "failed");
    assert_eq!(info["error"]["message"], "stream failed");
    assert_eq!(info["time"]["created"], 10);
    assert_eq!(info["mode"], "normal");
    assert_eq!(info["parentID"], "parent");

    payload.outcome = ev::LlmReplyOutcome::Abandoned {
        reason: "replaced".into(),
    };
    let info = reply_failed_info(&payload, None).unwrap();
    assert_eq!(info["error"]["message"], "replaced");
}

#[test]
fn blocks_map_to_wire_parts() {
    let updated = part_updated(&block(ev::LlmBlockContent::Text {
        text: "hello".into(),
    }))
    .unwrap();
    assert_eq!(updated.session_id, "s");
    let Some(Part::TextPart(text)) = updated.part else {
        panic!("expected a text part");
    };
    assert_eq!(text.text, "hello");
    assert_eq!(text.time.unwrap().start, 10.0);
    assert_eq!(text.time.unwrap().end, Some(20.0));

    let reasoning = part_updated(&block(ev::LlmBlockContent::Reasoning {
        text: "think".into(),
        signature: Some("sig".into()),
    }))
    .unwrap();
    let Some(Part::ReasoningPart(part)) = reasoning.part else {
        panic!("expected a reasoning part");
    };
    assert_eq!(part.metadata.unwrap()["signature"], "sig");

    let tool = part_updated(&block(ev::LlmBlockContent::Tool {
        call_id: "call-1".into(),
        tool: "read".into(),
        input: json!({ "path": "a" }),
    }))
    .unwrap();
    let Some(Part::ToolPart(part)) = tool.part else {
        panic!("expected a tool part");
    };
    assert_eq!(part.call_id, "call-1");
    assert!(matches!(part.state, ToolState::Running(_)));
}

fn tool_call(result: ToolResult) -> ev::ToolCallCompleted {
    ev::ToolCallCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        call_id: "call-1".into(),
        tool: "read".into(),
        input: json!({ "path": "a" }),
        block: ev::BlockLocation {
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            started_at_ms: 10,
        },
        result,
        ended_at_ms: 20,
    }
}

#[test]
fn tool_call_results_update_the_tool_part_unless_skipped() {
    let done = tool_call_part_updated(&tool_call(ToolResult::Completed("ok".into()))).unwrap();
    let Some(Part::ToolPart(part)) = done.part else {
        panic!("expected a tool part");
    };
    assert_eq!(part.call_id, "call-1");
    let state = serde_json::to_value(&part.state).unwrap();
    assert_eq!(state["output"], "ok");

    let failed = tool_call_part_updated(&tool_call(ToolResult::Cancelled)).unwrap();
    let Some(Part::ToolPart(part)) = failed.part else {
        panic!("expected a tool part");
    };
    assert!(serde_json::to_string(&part.state).unwrap().contains("cancelled"));

    assert!(tool_call_part_updated(&tool_call(ToolResult::Skipped)).is_none());
    assert!(tool_call_part_updated(&tool_call(ToolResult::OutcomeUnknown)).is_none());
}

#[test]
fn chunks_carry_the_wire_field_name() {
    let chunk = ev::LlmChunkReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        part_id: "prt_0".into(),
        field: ev::LlmChunkField::Thinking,
        chunk: "th".into(),
    };
    let delta = part_delta(&chunk);
    assert_eq!(delta.field, "thinking");
    assert_eq!(delta.delta, "th");
    assert_eq!(delta.part_id, "prt_0");
}
```

`ErrorPhase`、`LoopErrorReason`、`ToolState` 补进对应的 `use`。`SessionId`、`TurnId`、`RunId`、`AgentIdentity`、`AgentState` 的构造方式以编译为准：有 `From<&str>` 就用 `from`，有 `new` 就用 `new`，有 `Default` 就用 `default`；只调整构造写法，不改断言。

`run_outcome_maps_to_the_completion_reason` 里 wire 的 `reason` 序列化出来的 JSON 如果不是这里的写法，以 `cargo test` 的实际输出为准修改期望值；三种原因必须互不相同，并且「请求过中止」和「被中断」落在同一个原因上。

在 `runtime_events.rs` 末尾挂载测试：

```rust
#[cfg(test)]
#[path = "../../../tests/unit/service/runtime_events/tests.rs"]
mod tests;
```

- [ ] **Step 2: 运行，确认失败**

```powershell
cargo test --manifest-path crates/core/bootstrap/Cargo.toml --lib service::runtime_events
```

Expected: 编译失败，找不到模块 `service::runtime_events`。

- [ ] **Step 3: 实现转换模块**

新建 `crates/core/bootstrap/src/service/runtime_events.rs`，在 `service.rs` 里 `mod context_events;` 的下一行加 `mod runtime_events;`。

```rust
//! agent-runtime 的领域事件到对外 wire 结构的转换。
//!
//! agent-runtime 只发布领域事件；对外事件的名称和载荷在这里生成。全部是不依赖总线状态的
//! 纯函数，`startup.rs` 只负责注册映射。

use agent_runtime_contracts::execution_and_scheduling::events as ev;
use agent_runtime_contracts::execution_and_scheduling::{LoopOutcome, ToolResult, VisibilityStatus};
use core_wire::events::message::{
    EventMessagePartDeltaProperties, EventMessagePartUpdatedProperties, Part, ReasoningPart,
    ReasoningPartTime, ReasoningPartType, TextPart, TextPartTime, TextPartType, ToolPart,
    ToolPartType, ToolState, ToolStateCompleted, ToolStateCompletedStatus, ToolStateCompletedTime,
    ToolStateError, ToolStateErrorStatus, ToolStateErrorTime, ToolStateRunning,
    ToolStateRunningStatus, ToolStateRunningTime,
};
use core_wire::events::session::{
    EventSessionCompletedProperties, EventSessionCompletedPropertiesReason,
    EventSessionCompletedPropertiesReasonVariant1, EventSessionCompletedPropertiesReasonVariant2,
    EventSessionCompletedPropertiesReasonVariant3, EventSessionErrorProperties,
    EventSessionErrorPropertiesError, EventSessionIdleProperties,
    EventSessionStateChangedProperties, EventSessionStateChangedPropertiesState, UnknownError,
    UnknownErrorData, UnknownErrorName,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// 对外状态：忙碌对应 wire 里的 `running`。
pub(crate) fn session_state_changed(
    payload: &ev::AgentStatusChanged,
) -> EventSessionStateChangedProperties {
    let state = match payload.status {
        VisibilityStatus::Idle => EventSessionStateChangedPropertiesState::Idle,
        VisibilityStatus::Busy => EventSessionStateChangedPropertiesState::Running,
        VisibilityStatus::RequiresAction => {
            EventSessionStateChangedPropertiesState::RequiresAction
        }
    };
    EventSessionStateChangedProperties {
        session_id: payload.identity.session_id.to_string(),
        state,
    }
}

/// 新状态是空闲时才有 `session.idle`。
pub(crate) fn session_idle(
    payload: &ev::AgentStatusChanged,
) -> Option<EventSessionIdleProperties> {
    (payload.status == VisibilityStatus::Idle).then(|| EventSessionIdleProperties {
        session_id: payload.identity.session_id.to_string(),
        running_subagents: None,
    })
}

/// 请求过中止或被中断按中止报告；否则失败按失败，其余按完成。
pub(crate) fn session_completed(payload: &ev::AgentCompleted) -> EventSessionCompletedProperties {
    let reason = if payload.abort_requested || payload.outcome == LoopOutcome::Interrupted {
        EventSessionCompletedPropertiesReason::Variant3(
            EventSessionCompletedPropertiesReasonVariant3::Aborted,
        )
    } else if payload.outcome == LoopOutcome::Failed {
        EventSessionCompletedPropertiesReason::Variant2(
            EventSessionCompletedPropertiesReasonVariant2::Failed,
        )
    } else {
        EventSessionCompletedPropertiesReason::Variant1(
            EventSessionCompletedPropertiesReasonVariant1::Completed,
        )
    };
    EventSessionCompletedProperties {
        session_id: payload.identity.session_id.to_string(),
        prompt_id: payload.run_id.to_string(),
        reason,
        error: None,
    }
}

/// 有错误信息才发 `session.error`：优先取最后一个 Loop 错误，没有时取实例级故障。
pub(crate) fn session_error(
    payload: &ev::AgentCompleted,
) -> Option<EventSessionErrorProperties> {
    let (error_code, message, reference) = if let Some(error) = payload.errors.last() {
        (
            format!("{:?}:{:?}", error.phase, error.reason),
            error.message.clone(),
            error.turn_id.as_ref().map(ToString::to_string),
        )
    } else if let Some(error) = &payload.instance_error {
        (format!("{error:?}"), error.to_string(), None)
    } else {
        return None;
    };
    Some(EventSessionErrorProperties {
        session_id: Some(payload.identity.session_id.to_string()),
        error: Some(EventSessionErrorPropertiesError::UnknownError(UnknownError {
            name: UnknownErrorName::UnknownError,
            error_code: Some(error_code),
            data: UnknownErrorData {
                message,
                field_ref: reference,
            },
        })),
    })
}

/// `message.created` 的 `info`：助手消息的头，正文为空。
pub(crate) fn reply_started_info(
    payload: &ev::LlmReplyStarted,
    parent_id: Option<&str>,
) -> Value {
    serde_json::json!({
        "id": payload.message_id,
        "sessionID": payload.session_id,
        "role": "assistant",
        "time": { "created": now_ms() },
        "parentID": parent_id,
        "providerID": payload.provider_id,
        "modelID": payload.model_id,
        "mode": if payload.mode.is_empty() { "normal" } else { payload.mode.as_str() },
    })
}

/// 回复被放弃或失败时 `message.updated` 的 `info`；成功结束时没有这条通知。
pub(crate) fn reply_failed_info(
    payload: &ev::LlmReplyCompleted,
    parent_id: Option<&str>,
) -> Option<Value> {
    let error = match &payload.outcome {
        ev::LlmReplyOutcome::Completed => return None,
        ev::LlmReplyOutcome::Abandoned { reason } => reason.clone(),
        ev::LlmReplyOutcome::Failed { error } => error.clone(),
    };
    Some(serde_json::json!({
        "id": payload.message_id,
        "sessionID": payload.session_id,
        "role": "assistant",
        "time": { "created": payload.created_at_ms, "completed": now_ms() },
        "parentID": parent_id,
        "providerID": payload.provider_id,
        "modelID": payload.model_id,
        "mode": if payload.mode.is_empty() { "normal" } else { payload.mode.as_str() },
        "finish": "failed",
        "error": { "message": error },
    }))
}

/// `message.part.updated` 的载荷：内容块的完整状态。
pub(crate) fn part_updated(
    payload: &ev::LlmBlockReceived,
) -> Option<EventMessagePartUpdatedProperties> {
    Some(EventMessagePartUpdatedProperties {
        session_id: payload.session_id.to_string(),
        part: wire_part(&payload.session_id.to_string(), &payload.block)?,
        time: now_ms() as f64,
        task_id: None,
        agent_id: None,
        background_query: None,
    })
}

/// `message.part.delta` 的载荷：内容块的一小块。
pub(crate) fn part_delta(payload: &ev::LlmChunkReceived) -> EventMessagePartDeltaProperties {
    EventMessagePartDeltaProperties {
        session_id: payload.session_id.to_string(),
        message_id: payload.message_id.clone(),
        part_id: payload.part_id.clone(),
        field: match payload.field {
            ev::LlmChunkField::Text => "text",
            ev::LlmChunkField::Thinking => "thinking",
            ev::LlmChunkField::ToolInput => "tool_input",
        }
        .to_owned(),
        delta: payload.chunk.clone(),
        display_delta: None,
        agent_id: None,
        background_query: None,
    }
}

/// 工具调用结束后的 `message.part.updated`：被跳过和结果未知时不发布。
pub(crate) fn tool_call_part_updated(
    payload: &ev::ToolCallCompleted,
) -> Option<EventMessagePartUpdatedProperties> {
    let state = match &payload.result {
        ToolResult::Completed(output) => ToolState::Completed(ToolStateCompleted {
            status: ToolStateCompletedStatus::Completed,
            input: tool_input(&payload.input),
            output: output.clone(),
            title: String::new(),
            metadata: BTreeMap::new(),
            time: ToolStateCompletedTime {
                start: payload.block.started_at_ms as f64,
                end: payload.ended_at_ms as f64,
                compacted: None,
            },
            attachments: None,
        }),
        ToolResult::Cancelled => tool_error(payload, "operation was cancelled"),
        ToolResult::Failed(error) | ToolResult::Rejected(error) => tool_error(payload, error),
        ToolResult::Skipped | ToolResult::OutcomeUnknown => return None,
    };
    Some(EventMessagePartUpdatedProperties {
        session_id: payload.session_id.to_string(),
        part: Part::ToolPart(ToolPart {
            id: payload.block.part_id.clone(),
            session_id: payload.session_id.to_string(),
            message_id: payload.block.message_id.clone(),
            field_type: ToolPartType::Tool,
            call_id: payload.call_id.clone(),
            tool: payload.tool.clone(),
            state,
            metadata: None,
        }),
        time: now_ms() as f64,
        task_id: None,
        agent_id: None,
        background_query: None,
    })
}

fn tool_error(payload: &ev::ToolCallCompleted, error: &str) -> ToolState {
    ToolState::Error(ToolStateError {
        status: ToolStateErrorStatus::Error,
        input: tool_input(&payload.input),
        error: error.to_owned(),
        metadata: None,
        time: ToolStateErrorTime {
            start: payload.block.started_at_ms as f64,
            end: payload.ended_at_ms as f64,
        },
    })
}

/// 领域内容块到 wire 内容块；时间单位是 Unix 纪元起的毫秒数。
fn wire_part(session_id: &str, block: &ev::LlmBlock) -> Option<Part> {
    let start = block.started_at_ms as f64;
    let end = block.ended_at_ms.map(|ms| ms as f64);
    let id = block.part_id.clone();
    let message_id = block.message_id.clone();
    match &block.content {
        ev::LlmBlockContent::Text { text } => Some(Part::TextPart(TextPart {
            id,
            session_id: session_id.to_owned(),
            message_id,
            field_type: TextPartType::Text,
            text: text.clone(),
            synthetic: None,
            ignored: None,
            time: Some(TextPartTime { start, end }),
            metadata: None,
        })),
        ev::LlmBlockContent::Reasoning { text, signature } => {
            Some(Part::ReasoningPart(ReasoningPart {
                id,
                session_id: session_id.to_owned(),
                message_id,
                field_type: ReasoningPartType::Reasoning,
                text: text.clone(),
                metadata: signature.as_ref().map(|signature| {
                    BTreeMap::from([("signature".to_owned(), Value::String(signature.clone()))])
                }),
                time: ReasoningPartTime { start, end },
            }))
        }
        ev::LlmBlockContent::Tool { call_id, tool, input } => Some(Part::ToolPart(ToolPart {
            id,
            session_id: session_id.to_owned(),
            message_id,
            field_type: ToolPartType::Tool,
            call_id: call_id.clone(),
            tool: tool.clone(),
            state: ToolState::Running(ToolStateRunning {
                status: ToolStateRunningStatus::Running,
                input: tool_input(input),
                title: None,
                metadata: None,
                time: ToolStateRunningTime { start },
                elapsed_since_last_activity_ms: None,
            }),
            metadata: None,
        })),
    }
}

/// 工具入参转换成 wire 的键值表；参数不是对象时给出空表。
fn tool_input(input: &Value) -> BTreeMap<String, Value> {
    match input {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => BTreeMap::new(),
    }
}

/// 当前时间，Unix 纪元起的毫秒数。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "../../../tests/unit/service/runtime_events/tests.rs"]
mod tests;
```

wire 结构体的字段以 `core-wire` 当前版本为准。逐个对照两个来源，多出的字段按原文件补默认值：`startup.rs` 里原来的九个映射闭包，以及 agent-runtime 已经删除的 `part_snapshot.rs`（Task 6 删除，可在 git 历史里用 `git show HEAD~3:<路径>` 查看，提交次数以实际为准）。

- [ ] **Step 4: 单元测试通过**

```powershell
cargo test --manifest-path crates/core/bootstrap/Cargo.toml --lib service::runtime_events
```

Expected: 全部通过。

- [ ] **Step 5: 重新注册映射**

`startup.rs`：

1. 导入：删除 `use agent_runtime_events::{...}`，改为 `use agent_runtime_contracts::execution_and_scheduling::events as ev;`，并按该文件现有的导入风格引入 `runtime_events` 模块。
2. 删除 `assistant_failed`、`assistant_started`、`part_updated`、`part_delta`、`state_changed`、`idle`、`completed`、`failed` 八个映射，换成下面的九个。每个映射的结构与原来相同：`EventMapping::<E>::new(名称, 节流, 闭包)`，闭包返回 `Option<Notification>`。

```rust
    // 运行时的会话事件：只属于一个会话，不进入全局事件流。
    let state_changed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentStatusChangedEvent>::new(
            "agent_status_changed",
            Some(SESSION_STATUS_INTERVAL),
            move |payload| {
                runtime_notice(
                    &store,
                    &sessions,
                    "session.state_changed",
                    payload.identity.session_id.as_str(),
                    serde_json::to_value(runtime_events::session_state_changed(&payload)).ok()?,
                )
            },
        )
        .into()
    };
    // 状态变为空闲时追加 `session.idle`；它不节流，所以单独注册一条映射。
    let idle = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentStatusChangedEvent>::new("agent_status_idle", None, move |payload| {
            let properties = runtime_events::session_idle(&payload)?;
            let session_id = properties.session_id.clone();
            runtime_notice(
                &store,
                &sessions,
                "session.idle",
                session_id.as_str(),
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    let completed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentCompletedEvent>::new("agent_completed", None, move |payload| {
            let session_id = payload.identity.session_id.to_string();
            runtime_notice(
                &store,
                &sessions,
                "session.completed",
                session_id.as_str(),
                serde_json::to_value(runtime_events::session_completed(&payload)).ok()?,
            )
        })
        .into()
    };
    // 有错误信息才发 `session.error`，同样单独注册一条映射。
    let failed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentCompletedEvent>::new("agent_completed_error", None, move |payload| {
            let properties = runtime_events::session_error(&payload)?;
            let session_id = properties.session_id.clone()?;
            runtime_notice(
                &store,
                &sessions,
                "session.error",
                session_id.as_str(),
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    // 模型回复开始：`message.created` 先认定这一轮的助手消息。
    let reply_started = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmReplyStartedEvent>::new("llm_reply_started", None, move |payload| {
            let session_id = payload.session_id.to_string();
            let parent_id = sessions.parent_for_assistant(session_id.as_str());
            let mut notification =
                identified(&store, &sessions, "message.created", session_id.as_str())?;
            notification.payload["info"] =
                runtime_events::reply_started_info(&payload, parent_id.as_deref());
            Some(notification)
        })
        .into()
    };
    // 回复被放弃或失败：`message.updated`，`finish` 为失败并带原因。
    let reply_completed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmReplyCompletedEvent>::new(
            "llm_reply_completed",
            None,
            move |payload| {
                let session_id = payload.session_id.to_string();
                let parent_id = sessions.parent_for_assistant(session_id.as_str());
                let info = runtime_events::reply_failed_info(&payload, parent_id.as_deref())?;
                let mut notification =
                    identified(&store, &sessions, "message.updated", session_id.as_str())?;
                notification.payload["info"] = info;
                Some(notification)
            },
        )
        .into()
    };
    let block_received = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmBlockReceivedEvent>::new(
            "llm_block_received",
            None,
            move |payload| {
                runtime_notice(
                    &store,
                    &sessions,
                    "message.part.updated",
                    payload.session_id.as_str(),
                    serde_json::to_value(runtime_events::part_updated(&payload)?).ok()?,
                )
            },
        )
        .into()
    };
    let chunk_received = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmChunkReceivedEvent>::new(
            "llm_chunk_received",
            None,
            move |payload| {
                runtime_notice(
                    &store,
                    &sessions,
                    "message.part.delta",
                    payload.session_id.as_str(),
                    serde_json::to_value(runtime_events::part_delta(&payload)).ok()?,
                )
            },
        )
        .into()
    };
    // 工具调用结束后更新工具内容块的状态；被跳过和结果未知时转换函数返回空。
    let tool_call_completed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::ToolCallCompletedEvent>::new(
            "tool_call_completed",
            None,
            move |payload| {
                runtime_notice(
                    &store,
                    &sessions,
                    "message.part.updated",
                    payload.session_id.as_str(),
                    serde_json::to_value(runtime_events::tool_call_part_updated(&payload)?).ok()?,
                )
            },
        )
        .into()
    };
```

把组装映射列表的地方（原来放入那八个变量的位置）换成这九个变量，其余映射不动。

`SessionId` 如果不支持 `as_str()`，把上面所有 `.as_str()` 改成先 `to_string()` 再取 `&str`。

`context_events.rs`：删除 `assistant_message_started_info`、`assistant_message_failed_info` 两个函数、它们的文档和不再使用的导入。`crates/core/bootstrap/Cargo.toml` 删除 `agent-runtime-events` 依赖项。

- [ ] **Step 6: 改流式集成测试**

`tests/context_events_stream.rs`：把 `use agent_runtime_events::{...}` 换成 `use agent_runtime_contracts::execution_and_scheduling::events as ev;`。测试里手工发布旧事件的地方改为发布新事件，SSE 一侧的断言不变：

| 原来发布的事件 | 改为发布 |
|---|---|
| `AssistantMessageStartedEvent(AssistantMessageStarted { .. })` | `ev::LlmReplyStartedEvent(ev::LlmReplyStarted { session_id, run_id: RunId::new("run-1"), turn_id: TurnId::from("turn-1"), message_id, provider_id, model_id, mode })` |
| `AssistantMessageFailedEvent(AssistantMessageFailed { error, .. })` | `ev::LlmReplyCompletedEvent`，标识字段同上，外加 `created_at_ms`，`outcome: ev::LlmReplyOutcome::Failed { error }` |
| `MessagePartUpdatedEvent(EventMessagePartUpdated { properties, .. })` | `ev::LlmBlockReceivedEvent(ev::LlmBlockReceived { session_id, run_id, turn_id, block: domain_block(&properties.part) })` |
| `MessagePartDeltaEvent(EventMessagePartDelta { properties, .. })` | `ev::LlmChunkReceivedEvent`，字段取自 `properties`，`field` 按字符串换成 `LlmChunkField` |

测试数据仍用 wire 内容块描述，发布前用下面的辅助函数转成领域内容块。把它加进测试文件：

```rust
/// 测试数据仍用 wire 内容块描述；发布前转成领域内容块。
fn domain_block(part: &core_wire::events::message::Part) -> ev::LlmBlock {
    use core_wire::events::message::{Part, ToolState};
    let (part_id, message_id, content, started_at_ms, ended_at_ms) = match part {
        Part::TextPart(text) => (
            text.id.clone(),
            text.message_id.clone(),
            ev::LlmBlockContent::Text {
                text: text.text.clone(),
            },
            text.time.as_ref().map_or(0, |time| time.start as u64),
            text.time.as_ref().and_then(|time| time.end.map(|end| end as u64)),
        ),
        Part::ReasoningPart(reasoning) => (
            reasoning.id.clone(),
            reasoning.message_id.clone(),
            ev::LlmBlockContent::Reasoning {
                text: reasoning.text.clone(),
                signature: reasoning
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("signature"))
                    .and_then(|value| value.as_str())
                    .map(str::to_owned),
            },
            reasoning.time.start as u64,
            reasoning.time.end.map(|end| end as u64),
        ),
        Part::ToolPart(tool) => (
            tool.id.clone(),
            tool.message_id.clone(),
            ev::LlmBlockContent::Tool {
                call_id: tool.call_id.clone(),
                tool: tool.tool.clone(),
                input: tool_json_input(&tool.state),
            },
            tool_start_ms(&tool.state),
            None,
        ),
    };
    ev::LlmBlock {
        message_id,
        part_id,
        started_at_ms,
        ended_at_ms,
        content,
    }
}

/// 工具块三种状态里的入参，转回 JSON 对象。
fn tool_json_input(state: &ToolState) -> serde_json::Value {
    let input = match state {
        ToolState::Running(state) => state.input.clone(),
        ToolState::Completed(state) => state.input.clone(),
        ToolState::Error(state) => state.input.clone(),
    };
    serde_json::to_value(input).unwrap_or_default()
}

/// 工具块三种状态里的开始时间。
fn tool_start_ms(state: &ToolState) -> u64 {
    let start = match state {
        ToolState::Running(state) => state.time.start,
        ToolState::Completed(state) => state.time.start,
        ToolState::Error(state) => state.time.start,
    };
    start as u64
}
```

`ToolState` 的变体里如果还有第四种，补上对应的分支。如果原来的测试数据里有工具块完成或出错状态的用例，改为发布 `ev::ToolCallCompletedEvent`：`call_id`、`tool`、`input` 取自数据，`block` 用 `ev::BlockLocation { message_id, part_id, started_at_ms }`，`result` 按数据里的状态选 `ToolResult::Completed` 或 `ToolResult::Failed`，`ended_at_ms` 取数据里的结束时间。

- [ ] **Step 7: 运行测试**

```powershell
cargo test --manifest-path crates/core/bootstrap/Cargo.toml --test context_events_stream
cargo check --manifest-path crates/core/bootstrap/Cargo.toml --all-targets
```

Expected: 集成测试全部通过；编译检查通过。如果 `tests/unit/observability/tests.rs` 等文件还引用 `agent_runtime_events`，把引用改成新事件或删除对应断言，再运行一次。

- [ ] **Step 8: 提交**

提交标题：`[Feature] SSE 映射改从 agent-runtime 的领域事件转换`。验证方式勾选单元测试、集成测试；覆盖场景写「会话状态、空闲、完成、错误、消息创建与失败、内容块与小块、工具结果九种映射」；异常检查写「回复成功结束不产生失败通知，工具被跳过不产生内容块更新」；风险写「对外事件名和载荷不变」。


### Task 9: session-controller、compact-auto 和文档

**Files:**
- Modify: `crates/core/plugins/session-controller/src/event.rs`、`crates/core/plugins/session-controller/Cargo.toml`
- Modify: `crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_auto.rs`、`crates/core/plugins/context-management/session-management/src/codeagent/compact_auto/compact_auto.rs`（仅注释）
- Modify: `docs/agent-runtime-events.md`、`docs/execution-and-scheduling/agent-loop/03-turn-and-phases.md`
- Modify: `crates/core/plugins/tools-and-extensions/hook-management/event-compatibility.zh.md`（仅事件名）
- Add: `docs/superpowers/plans/2026-12-08-agent-runtime-events.md`（本计划）

- [ ] **Step 1: session-controller 改读领域载荷**

`event.rs`：导入改为

```rust
use agent_runtime_contracts::execution_and_scheduling::events as ev;
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
```

删除 `use agent_runtime_events::{...}` 和 `use core_wire::events::session::EventSessionStateChangedPropertiesState`；`SessionStatus` 相关的 wire 导入保留，它们用于 session-controller 自己发布的 `session.status`。

两个监听器改为：

```rust
    let _status_changed = ctx
        .on(Listener::<ev::AgentStatusChangedEvent>::sync({
            let emitter = emitter.clone();
            let status_seq = Arc::clone(&status_seq);
            move |_, payload| {
                let status = match payload.status {
                    VisibilityStatus::Idle => SessionStatus::Idle(SessionStatusIdle {
                        field_type: SessionStatusIdleType::Idle,
                        running_subagents: None,
                    }),
                    VisibilityStatus::Busy => busy_status(),
                    VisibilityStatus::RequiresAction => {
                        SessionStatus::RequiresAction(SessionStatusRequiresAction {
                            field_type: SessionStatusRequiresActionType::RequiresAction,
                            details: SessionStatusRequiresActionDetails {
                                tool_name: String::new(),
                                action_description: String::new(),
                                tool_use_id: String::new(),
                                request_id: String::new(),
                                input: None,
                            },
                        })
                    }
                };
                emit_status(
                    &emitter,
                    &status_seq,
                    payload.identity.session_id.to_string(),
                    status,
                );
                Ok(())
            }
        }))
        .map_err(io::Error::other)?;

    let _created = ctx
        .on(Listener::<ev::AgentCreatedEvent>::sync({
            let emitter = emitter.clone();
            let status_seq = Arc::clone(&status_seq);
            move |_, payload| {
                emit_status(
                    &emitter,
                    &status_seq,
                    payload.identity.session_id.to_string(),
                    busy_status(),
                );
                Ok(())
            }
        }))
        .map_err(io::Error::other)?;
```

原来 `state_changed` 监听器里 `match payload.properties.state` 的三个分支和那行 `use` 一并删除。模块文档里的 `session/state_changed`、`agent/created` 改为 `agent-runtime/agent.status_changed`、`agent-runtime/agent.created`。`Cargo.toml` 删除 `agent-runtime-events` 依赖项。

- [ ] **Step 1b: 把 `SessionStatusEvent` 移到 session-controller**

`session.status` 是 session-controller 自己发布的事件，它的类型目前定义在本仓的 `agent-runtime-events` crate 里。Task 10 要删除那个 crate，所以先把类型移到它的发布方。

`crates/core/plugins/session-controller/src/event.rs` 顶部，在 `use` 之后加：

```rust
/// `session.status`：会话状态通知，由 session-controller 发布；载荷是对外的会话状态结构。
pub struct SessionStatusEvent;

impl Event for SessionStatusEvent {
    const NAME: &'static str = "session.status";
    type Args = EventSessionStatus;
    type Output = ();
}
```

`Event` 从 `cordis_plugin_sdk` 导入。`crates/core/plugins/session-controller/src/lib.rs` 把 `mod event;` 改为 `pub mod event;`，并在导出列表里加 `pub use event::SessionStatusEvent;`。

`crates/core/bootstrap/src/service/startup.rs` 里 `status` 映射监听的 `SessionStatusEvent` 改为从 `codeagent_plugin_session_controller::SessionStatusEvent` 导入。`crates/core/bootstrap/Cargo.toml` 删除 `agent-runtime-events` 依赖项（Task 8 因为这个类型保留了它）。确认：

```powershell
git grep -n 'agent_runtime_events' -- crates
```

Expected: 只剩 `crates/core/contracts/agent-runtime-events/` 目录自身的输出。

- [ ] **Step 2: compact-auto 的注释**

两个文件第 1 行注释里的 `agent-runtime/loop-stage` 改为 `agent-runtime/loop.stage`。代码不变：它按类型订阅 `LoopStageEvent`，该类型在 Task 4 之后指向新事件。

- [ ] **Step 3: 文档**

`docs/agent-runtime-events.md`：

1. 5.3 的 `AgentCompleted` 结构体，在 `stop_reason` 之后加一行：

```rust
    pub abort_requested: bool,
```

   字段表加一行：

```markdown
| `abort_requested` | 这次运行结束前是否收到过中止请求。中止和自然结束同时发生时，对外仍按中止报告 |
```

2. 文首的状态行改为：

```markdown
> 状态：实现中，对应分支 `feat/agent-runtime-events`。更新：2026-12-08。
```

3. `crates/core/plugins/tools-and-extensions/hook-management/event-compatibility.zh.md` 第 22 到 24 行附近的表格还引用旧的 Loop 事件名：`agent-runtime/loop-stage` 改为 `agent-runtime/loop.stage`，`loop-phase-waterfall` 改为 `agent-runtime/loop.phase`，`loop-continuation-waterfall` 改为 `agent-runtime/loop.continuation`。只改事件名，表格其余内容不动。

4. 11.1 整节替换为：

```markdown
### 11.1 事件类型所在的 crate

事件类型和载荷定义在契约仓 CodeAgentContracts 的 `agent-runtime-contracts` crate，模块路径是 `services::execution_and_scheduling::events`。`loop_events` 里的旧事件类型保留并标记为 deprecated；本仓原来的 `agent-runtime-events` crate 已删除。
```

`docs/execution-and-scheduling/agent-loop/03-turn-and-phases.md` 的 6.3.1：把事件表和其后「四个事件类型定义在 `agent-runtime-events` crate…」一段替换为下面一段，该节其余文字里出现的旧事件名 `agent-runtime/assistant-message-started`、`agent-runtime/assistant-message-failed`、`agent-runtime/message-part-updated`、`agent-runtime/message-part-delta` 依次改为 `agent-runtime/loop.llm_reply_started`、`agent-runtime/loop.llm_reply_completed`、`agent-runtime/loop.llm_block_received`、`agent-runtime/loop.llm_chunk_received`。

```markdown
模型回复的事件由 agent-runtime 以领域载荷发布，共四个：回复开始、回复结束、内容块完整状态、内容块小块。事件名、载荷和发布规则见 [Agent Runtime 事件设计](../../../agent-runtime-events.md)。
```

- [ ] **Step 4: 编译与测试**

```powershell
cargo test --manifest-path crates/core/plugins/session-controller/Cargo.toml
cargo test --manifest-path crates/core/plugins/context-management/session-management/Cargo.toml --test codeagent_compact_auto
```

Expected: 通过。

- [ ] **Step 5: 提交**

提交标题：`[Feature] 事件消费方改用 agent-runtime 的领域事件`。类型勾选 Feature；验证方式勾选单元测试、集成测试；覆盖场景写「session.status 转发、compact-auto 的轮次开始订阅」；风险写「`session.status` 对外输出不变」。

```powershell
git add crates/core/plugins/session-controller crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_auto.rs crates/core/plugins/context-management/session-management/src/codeagent/compact_auto/compact_auto.rs docs/agent-runtime-events.md docs/execution-and-scheduling/agent-loop/03-turn-and-phases.md crates/core/plugins/tools-and-extensions/hook-management/event-compatibility.zh.md docs/superpowers/plans/2026-12-08-agent-runtime-events.md
git commit -F tmp/commit-msg.txt
Remove-Item tmp/commit-msg.txt
```

### Task 10: 去掉 agent-runtime 对 wire 的依赖，删除旧事件 crate

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime/Cargo.toml`、根 `Cargo.toml`
- Delete: `crates/core/contracts/agent-runtime-events/`

- [ ] **Step 1: 确认没有残留引用**

```powershell
git grep -n -E 'agent_runtime_events|agent-runtime-events|core_wire' -- crates/core/plugins/execution-and-scheduling/agent-runtime crates/core/bootstrap crates/core/plugins/session-controller
```

Expected: 没有输出。有输出就先清除这些引用。

- [ ] **Step 2: 删除依赖和 crate**

`crates/core/plugins/execution-and-scheduling/agent-runtime/Cargo.toml` 删除下面两行：

```toml
agent-runtime-events = { workspace = true }
core-wire = { workspace = true }
```

根 `Cargo.toml` 的 `members` 里删除 `"crates/core/contracts/agent-runtime-events",`，`[workspace.dependencies]` 里删除 `agent-runtime-events = { path = "crates/core/contracts/agent-runtime-events" }`。

```powershell
git rm -r crates/core/contracts/agent-runtime-events
```

- [ ] **Step 3: 编译与门禁**

```powershell
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo check -p codeagent-plugin-agent-runtime --all-targets
```

Expected: 两个脚本无报错；编译通过。

- [ ] **Step 4: 提交**

提交标题：`[Other] 删除被新事件取代的 agent-runtime-events crate`。类型勾选 Other；验证方式勾选集成测试；风险写「该 crate 没有剩余消费方，旧事件类型在契约仓保留」。

### Task 11: 整体验证

**Files:** 无新增；可能修正测试。

- [ ] **Step 1: 全量编译与相关测试**

```powershell
cargo check --workspace --all-targets
cargo test -p codeagent-plugin-agent-runtime
cargo test --manifest-path crates/core/bootstrap/Cargo.toml --test context_events_stream
cargo test --manifest-path apps/server/Cargo.toml --test model_stream_signals
```

Expected: 全部通过。`model_stream_signals` 断言的是 SSE 流上的事件序列，它通过说明对外输出没有变化。

这时不要加 `--locked`：本地的 `[patch]` 会改写 `Cargo.lock`。

- [ ] **Step 2: 处理发现的问题**

只修与本次改动有关的问题。如果失败来自契约仓本地检出里本仓尚未跟上的改动（契约仓默认分支比本仓当前锁定的版本多 13 个提交，涉及 `fs-contracts`、`task-jobs-contracts` 和工具运行时的 after 钩子），不要在本次改动里修：记下失败的测试名和报错，交给用户决定。

- [ ] **Step 3: 提交**

有修正就提交，标题 `[Bug] 修正事件改造后暴露的测试`；没有修正则跳过。

### Task 12: 契约合入后收尾

**前置条件：** 契约仓的 `feat/agent-runtime-events` 已经合入默认分支。合入之前不要执行本任务，也不要修改 `Cargo.lock`。

- [ ] **Step 1: 去掉本地补丁**

```powershell
git diff --stat -- .cargo/config.toml
git checkout -- .cargo/config.toml
git diff --exit-code -- .cargo/config.toml
```

Expected: `config.toml` 恢复为提交里的内容，最后一条命令没有输出。

- [ ] **Step 2: 刷新契约依赖**

```powershell
cargo update
git diff --stat -- Cargo.lock
```

Expected: `Cargo.lock` 里契约仓各个 crate 的 `source` 指向合入后的提交。

- [ ] **Step 3: 带锁文件验证**

```powershell
cargo check --workspace --all-targets --locked
cargo test -p codeagent-plugin-agent-runtime
cargo test --manifest-path crates/core/bootstrap/Cargo.toml --test context_events_stream
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
```

Expected: 全部通过。

- [ ] **Step 4: 提交锁文件**

提交标题：`[Other] 刷新 CodeAgentContracts 锁定版本以引入 agent-runtime 事件契约`。类型勾选 Other；验证方式勾选集成测试；风险写「契约仓合入后的全部改动一并进入本仓」。

- [ ] **Step 5: 收尾检查**

```powershell
git status --short
git log --oneline origin/master..HEAD
```

Expected: 工作区里只剩用户原有的在途文件；分支上与本次改动有关的提交都在。向用户报告：契约仓分支的提交状态、本仓分支的提交列表、Task 11 Step 2 里记录的遗留问题（如果有）。

## 清理审查

每个任务提交前检查有没有留下不再需要的内容：临时的提交消息文件、调试输出、被取代的测试和辅助类型。计划里已经列明的删除项：

- `part_snapshot.rs`（内容块构造迁到 bootstrap）
- `tests/unit/v2/loop_runtime/handle.rs` 里的状态通知测试和 `TransitionGate`（句柄不再发通知，顺序由实例层保证）
- `crates/core/contracts/agent-runtime-events/` 整个目录（类型全部被新事件取代，消费方清零）
- `context_events.rs` 里的两个助手函数（迁到 `runtime_events.rs`）
- `handle.rs` 里的 `transition_gate` 测试钩子（只服务于已删除的测试）
