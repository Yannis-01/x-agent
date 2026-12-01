# Agent Runtime V2 与 Agent Loop V5 核心实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在新 `agent-runtime-v2` crate 中实现 contracts、完整 Agent Loop V5 和三个可替换的空 delegate。

**Architecture:** `core-contracts` 提供 Runtime/Loop 的稳定数据结构和错误类型。V2 crate 内的 Loop 模块以一个 `RunId` 为边界，创建私有 `LoopContext`，按 Turn 执行四阶段协议，并通过 `LoopReport` 向 Runtime 汇报。三个外部能力以 trait delegate 注入，首期由空实现完成。

**Tech Stack:** Rust 2024、Tokio、Serde、thiserror、Cordis plugin SDK、现有 `core-contracts` ID 与取消令牌类型。

**Spec:** `docs/superpowers/specs/2026-12-01-agent-runtime-v2-design.md`

## Global Constraints

- 生产代码位于 `crates/`，插件入口使用 `src/plugin.rs`。
- 测试位于 crate 同级 `tests/`，单元测试放 `tests/unit/`，不得在 `src/` 中放测试目录或独立测试文件。
- V2 只使用 `cordis-plugin-sdk`，不复制或修改 Cordis 实现。
- 三个 execute delegate 首期为空实现，但必须保留最终 delegate 边界和取消语义。
- 一个 Loop 只绑定一个 `RunId`，一个 Loop 可以有多个 Turn。
- Runtime 只消费 `LoopReport`，不读取或重建 `LoopContext`。

---

### Task 1: 注册 workspace 成员与 execution-and-scheduling contracts

**Files:**
- Modify: `Cargo.toml`
- Create: `crates/core/contracts/core-contracts/src/execution_and_scheduling/mod.rs`
- Create: `crates/core/contracts/core-contracts/src/execution_and_scheduling/ids.rs`
- Create: `crates/core/contracts/core-contracts/src/execution_and_scheduling/runtime.rs`
- Create: `crates/core/contracts/core-contracts/src/execution_and_scheduling/loop.rs`
- Create: `crates/core/contracts/core-contracts/src/execution_and_scheduling/delegates.rs`
- Modify: `crates/core/contracts/core-contracts/src/lib.rs`
- Test: `crates/core/contracts/core-contracts/tests/execution_and_scheduling.rs`

**Interfaces:**
- Produces `RunAgentRequest`, `Prompt`, `Attachment`, `AgentOptions`, `ToolPolicy`, `ModelRef`, `AgentExtras`, `AgentContext`.
- Produces `LoopInput`, `LoopStatus`, `LoopSnapshot`, `AbortResult`, `LoopReport`, `LoopOutcome`, `CleanupReport`, `TurnSummary`, `UsageSummary`, `ContinuationRecord`.
- Produces the Session, Context Assembly, Model Request and Tool Execution delegate traits and their input/output/error types.

- [ ] **Step 1: Write the failing contract tests**

```rust
#[test]
fn run_agent_request_round_trips_through_json() {
    let request = RunAgentRequest::new(
        SessionId::from("session-1"),
        Prompt::text("hello"),
        AgentOptions::new(AgentId::from("agent-1"), "assistant"),
    );
    let encoded = serde_json::to_string(&request).unwrap();
    let decoded: RunAgentRequest = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.session_id, SessionId::from("session-1"));
}

#[test]
fn completed_report_is_safe_to_release() {
    let report = LoopReport::completed(
        RuntimeId::from("rt"), SessionId::from("s"),
        AgentInstanceId::from("i"), SubmissionId::from("sub"), RunId::from("run"),
    );
    assert!(report.cleanup.safe_to_release);
}
```

- [ ] **Step 2: Run `cargo test -p core-contracts --test execution_and_scheduling` and verify it fails because the module and types do not exist.**
- [ ] **Step 3: Implement the contracts using existing IDs, cancellation and serde conventions. Keep `LoopReport::completed` responsible for a Completed outcome and safe cleanup.**
- [ ] **Step 4: Run the same command and verify it passes.**
- [ ] **Step 5: Commit with `git commit -m "feat: add execution and scheduling contracts"`.**

### Task 2: Scaffold the V2 crate and plugin descriptor

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/Cargo.toml`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/lib.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/descriptor.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/plugin.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/plugin.rs`

**Interfaces:** Produces `DESCRIPTOR`, `PLUGIN_ID`, `Activation` and `Factory`, with package name `codeagent-plugin-agent-runtime-v2` and plugin ID `agent_runtime_v2`.

- [ ] **Step 1: Write a test asserting `PLUGIN_ID` and `Factory::activation().plugin_id()` are `agent_runtime_v2`.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test plugin` and verify it fails because the crate is not registered.**
- [ ] **Step 3: Add the crate to the workspace, depend on `core-contracts` and `cordis-plugin-sdk`, and implement the descriptor/plugin pattern from the old crate without copying its implementation modules.**
- [ ] **Step 4: Run the plugin test and verify it passes.**
- [ ] **Step 5: Commit with `git commit -m "feat: scaffold agent runtime v2 plugin"`.**

### Task 3: Implement LoopContext, Turn state, limits and empty delegates

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/mod.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/context.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/phases.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/delegates.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/delegates/context_assembly.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/delegates/model_request.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/delegates/tool_execution.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/loop_runtime/context.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/delegates.rs`

**Interfaces:** Produces `LoopContext`, `Turn`, `Phase`, `PhaseResult`, `LoopLimits`, `StopReason`, and empty implementations of all three execute delegates.

- [ ] **Step 1: Write a test that the empty delegates return empty results and honor an already-cancelled token.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test delegates --test context` and verify it fails because the types do not exist.**
- [ ] **Step 3: Implement `LoopContext` as the owner of one Run's Turn IDs, usage, continuation history, stop reason, errors and cleanup registrations. Empty delegates return empty values without writing Session state.**
- [ ] **Step 4: Run the focused tests and verify they pass.**
- [ ] **Step 5: Commit with `git commit -m "feat: add loop context and empty delegates"`.**

### Task 4: Implement the common Phase protocol and one Turn

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/engine.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/phase_protocol.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/phases.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/loop_runtime/phase_protocol.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/loop.rs`

**Interfaces:** Produces `LoopEngine::run_one_turn(&mut LoopContext) -> TurnReport` and ordered Before/After Waterfall execution.

- [ ] **Step 1: Write a trace test asserting Turn Start, Context Assembly, Model Request, Finalize and Turn End order when Model Request fails.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test loop --test phase_protocol` and verify it fails.**
- [ ] **Step 3: Implement control checks, Before Waterfall, Before Event, handler, After Waterfall, After Event and Stop Check. Model parsing stays inside Model Request. A Model Request failure skips Tool Execution but still invokes Finalize and Turn End.**
- [ ] **Step 4: Run the focused tests and verify they pass.**
- [ ] **Step 5: Commit with `git commit -m "feat: implement loop phase protocol"`.**

### Task 5: Implement Continuation Waterfall, limits and Turn loop

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/continuation.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/limits.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/engine.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/loop_runtime/continuation.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/loop_runtime/limits.rs`

**Interfaces:** Produces `ContinuationHandler::continue_turn(&LoopContext) -> ContinuationResult` and `LoopEngine::run() -> LoopReport`.

- [ ] **Step 1: Write tests for two Turns ending when `is_continue` becomes false, and for `max_turns` stopping before another Model Request.**
- [ ] **Step 2: Run the focused continuation/limits tests and verify they fail.**
- [ ] **Step 3: Record `ContinuationRecord` and check max turns, tokens, tool calls, duration and continuations at Turn and Phase checkpoints. Finalize or continuation errors prevent another Turn.**
- [ ] **Step 4: Run the focused tests and verify they pass.**
- [ ] **Step 5: Commit with `git commit -m "feat: add loop continuation and limits"`.**

### Task 6: Implement Abort, parallel Cleanup and LoopReport

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/cleanup.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/report.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/loop_runtime/engine.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/loop_runtime/abort.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/loop_runtime/cleanup.rs`

**Interfaces:** Produces `LoopHandle::run`, `LoopHandle::abort`, `LoopHandle::status`, and `CleanupRegistry::run_parallel(run_id) -> CleanupReport`.

- [ ] **Step 1: Write a test that Abort returns Accepted, prevents Continuation, waits for every cleanup listener and yields Interrupted.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test abort --test cleanup` and verify it fails.**
- [ ] **Step 3: Implement Running -> Interrupting, cancellation, current-Turn Finalize/Turn End, concurrent cleanup, error aggregation and one final report. Cleanup failure sets `safe_to_release = false` while allowing all listeners to finish.**
- [ ] **Step 4: Run the focused tests and verify they pass.**
- [ ] **Step 5: Commit with `git commit -m "feat: add loop abort cleanup and reports"`.**

### Task 7: Verify Loop V5 and review persistent contents

**Files:** Review `tmp/`, `target/`, generated snapshots, reports, fixtures and backups. Keep the legacy crate and its tests because current callers still use them.

- [ ] **Step 1: Run `python -B scripts/check_plugin_boundaries.py` and `python -B scripts/check_test_layout.py`.**
- [ ] **Step 2: Run `cargo test -p core-contracts --test execution_and_scheduling` and `cargo test -p codeagent-plugin-agent-runtime-v2`.**
- [ ] **Step 3: Remove only generated outputs proven obsolete and created by this plan.**
- [ ] **Step 4: Commit verification fixes with `git commit -m "test: verify agent loop v5 core"` when fixes were required.**
