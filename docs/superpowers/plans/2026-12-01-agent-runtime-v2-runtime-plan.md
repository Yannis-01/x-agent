# Agent Runtime V2 Supervisor Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在已完成 Loop V5 的 V2 crate 中实现 Agent Runtime Supervisor、实例生命周期、Session 编排、FIFO RunWorker、插件挂载和兼容迁移入口。

**Architecture:** Runtime 以 `SessionId -> AgentInstance` 注册表管理实例。每个实例拥有唯一 RunWorker，worker 顺序消费输入并通过 `LoopFactory` 创建 Loop。Runtime 只消费 `LoopReport`，按 RunId 和实例代次校验、生成 RunReport，并决定继续消费 Follow-up。

**Tech Stack:** Rust 2024、Tokio channels/tasks、Serde、thiserror、Cordis plugin SDK、`core-contracts` execution-and-scheduling contracts、现有 Session Management plugin。

**Spec:** `docs/superpowers/specs/2026-12-01-agent-runtime-v2-design.md`

**Prerequisite:** 完成 `docs/superpowers/plans/2026-12-01-agent-runtime-v2-loop-plan.md`，并使 V2 crate 的 Loop V5 测试通过。

## Global Constraints

- 生产代码位于 `crates/`，插件入口使用 `src/plugin.rs`。
- 测试位于 crate 同级 `tests/`，单元测试放 `tests/unit/`。
- 旧 `agent-runtime` crate 暂时保留，现有 bootstrap/server API 继续可用。
- 同一 AgentInstance 同时最多执行一个 Run，Run 完成证据是 `LoopReport`。
- Runtime 不读取 `LoopContext`，不重新判断 `LoopOutcome`，不把 `abort` 接受结果当作完成结果。
- Session 历史只由 Session delegate 持有，Runtime 不复制、持久化或删除历史。

---

### Task 1: Implement Session delegate and AgentInstance registry

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/delegates/session.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/registry.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/instance.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/lifecycle.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/runtime/registry.rs`

**Interfaces:** Produces `SessionDelegate::{query_session,resume_session,create_session}`, `AgentRegistry::get_or_create(session_id, options) -> Arc<AgentInstance>`, and `AgentInstance::{context,status,close}`.

- [ ] **Step 1: Write a test asserting matching options reuse the same instance and mismatched options return `AgentError::OptionsConflict`.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test registry` and verify it fails because the registry is missing.**
- [ ] **Step 3: Implement the registry with short `RwLock<HashMap<SessionId, Arc<AgentInstance>>>` sections. Store immutable `AgentContext` in the instance. The in-memory Session delegate returns Present/Absent and never copies history into Runtime.**
- [ ] **Step 4: Run the registry test and verify it passes.**
- [ ] **Step 5: Commit with `git commit -m "feat: add runtime registry and session delegate"`.**

### Task 2: Implement FIFO RunWorker and Run identity allocation

**Files:**
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/worker.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/instance.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/runtime/worker.rs`

**Interfaces:** Produces `AgentInstance::submit(AcceptedInput) -> RunAgentReceipt` and a `RunWorker` that allocates monotonic SubmissionId/RunId values and invokes `LoopFactory` once per input.

- [ ] **Step 1: Write a test submitting two inputs and asserting reports preserve submission order.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test worker` and verify it fails because RunWorker is missing.**
- [ ] **Step 3: Implement a bounded Tokio mpsc queue, one worker task per instance, one oneshot result per accepted input, and report validation by RunId and instance generation.**
- [ ] **Step 4: Run the worker test and verify it passes.**
- [ ] **Step 5: Commit with `git commit -m "feat: add agent instance run worker"`.**

### Task 3: Implement `run_agent` and report consumption

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/lib.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/runtime.rs`

**Interfaces:** Produces `AgentRuntime::run_agent(RunAgentRequest) -> Result<RunAgentReceipt, AgentError>` and report validation keyed by RuntimeId, AgentInstanceId, SubmissionId and RunId.

- [ ] **Step 1: Write a test asserting `run_agent` performs Session create/resume, starts Loop and returns a safe-to-release report.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test runtime` and verify it fails because `AgentRuntime::run_agent` is missing.**
- [ ] **Step 3: Implement request validation, registry lookup, Session query/create/resume, enqueue and immediate receipt return. Convert only a matching LoopReport. A late report becomes `AgentError::StaleReport` and cannot release the active slot.**
- [ ] **Step 4: Run the runtime test and verify it passes.**
- [ ] **Step 5: Commit with `git commit -m "feat: add run agent runtime flow"`.**

### Task 4: Implement abort, dispose and runtime shutdown

**Files:**
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/instance.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/worker.rs`
- Create: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime/shutdown.rs`
- Modify: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/runtime.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/runtime/abort.rs`
- Test: `crates/core/plugins/execution-and-scheduling/agent-runtime-v2/tests/unit/runtime/shutdown.rs`

**Interfaces:** Produces `AgentRuntime::abort(session_id, run_id) -> AbortReceipt`, `dispose(session_id)` and `shutdown(mode)`.

- [ ] **Step 1: Write a test asserting abort interrupts the active Run and prevents its queued follow-up from starting.**
- [ ] **Step 2: Run `cargo test -p codeagent-plugin-agent-runtime-v2 --test abort --test shutdown` and verify it fails because lifecycle control is missing.**
- [ ] **Step 3: Cancel pending inputs without calling LoopHandle::abort. For an active Run, cancel the token, call LoopHandle::abort and await the same worker report. Dispose waits for worker join before removing the mapping. Shutdown applies its mode to every instance and waits for all workers.**
- [ ] **Step 4: Run the focused lifecycle tests and verify they pass.**
- [ ] **Step 5: Commit with `git commit -m "feat: add runtime abort dispose and shutdown"`.**

### Task 5: Mount V2 while preserving legacy crate consumers

**Files:**
- Modify: `crates/core/bootstrap/Cargo.toml`
- Modify: `apps/server/Cargo.toml`
- Modify: `crates/core/bootstrap/src/service/runtime_plugins.rs`
- Modify: `crates/core/bootstrap/src/service/startup.rs`
- Test: `crates/core/bootstrap/tests/unit/service/runtime_v2.rs`
- Test: `apps/server/tests/runtime_v2.rs`

**Interfaces:** Produces a bootstrap mount for `codeagent-plugin-agent-runtime-v2::Factory` and keeps `codeagent-plugin-agent-runtime` for existing application, recovery and kernel APIs.

- [ ] **Step 1: Write a test asserting the builtin runtime reaches Active for plugin ID `agent_runtime_v2`.**
- [ ] **Step 2: Run `cargo test -p core-bootstrap --test runtime_v2` and verify it fails because the dependency and mount are absent.**
- [ ] **Step 3: Add the V2 path dependency to bootstrap and server test dependencies. In `crates/core/bootstrap/src/service/runtime_plugins.rs`, add `mount_v2`; call it from `crates/core/bootstrap/src/service/startup.rs` immediately after the existing `runtime_plugins::mount` call. Mount V2 with descriptor ID `agent_runtime_v2`, and leave old dependency and old plugin IDs intact.**
- [ ] **Step 4: Run `cargo test -p core-bootstrap --test runtime_v2` and the corresponding server test, then verify both pass.**
- [ ] **Step 5: Commit with `git commit -m "feat: mount agent runtime v2 alongside legacy services"`.**

### Task 6: Full verification and persistence cleanup review

**Files:** Review `tmp/`, `target/`, generated snapshots, reports, fixtures and backups. Modify only files required by verification failures.

- [ ] **Step 1: Run `python -B scripts/check_plugin_boundaries.py` and `python -B scripts/check_test_layout.py`.**
- [ ] **Step 2: Run `cargo test -p core-contracts --test execution_and_scheduling`, `cargo test -p codeagent-plugin-agent-runtime-v2`, `cargo test -p core-bootstrap --test runtime_v2` and `cargo check --workspace`.**
- [ ] **Step 3: Remove generated outputs proven obsolete and created by this work. Keep the legacy crate, tests and existing fixtures because current callers still use them.**
- [ ] **Step 4: Commit verification fixes with `git commit -m "test: verify agent runtime v2 integration"` when fixes were required.**
