# 子代理静默 fork（SilentFork）实现计划

> **已被取代**：`RunMode::SilentFork` / `SubagentForm::SilentFork` / `DispatchResult::SilentFork` 现已并入
> `DispatchInput.silent`（与运行方式正交，三种形态都支持），接口与落地状态以
> [子代理设计：状态与待办](../../execution-and-scheduling/agent_coordination/subagent/14-status-and-todo.md)
> 为准。本文保留为当时的实现记录，不要再按这里的四态枚举改代码。

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 新增 `RunMode::SilentFork`：继承父上下文的异步 fork，不写 meta、不登记任务、不发通知、不写派发台账；对外仍只用一套 `Subagent` 接口（dispatch / wait_subagents / get_subagent_result / terminate）。

**Architecture:** `RunMode` 扩展为四态并把原来的 `inherit_context`/`ephemeral` 布尔并入，形态请求只有一个入口。静默 fork 复用继承型的分叉骨架，但记录只留内存：派发与终态写入口按 `DispatchPlan::is_silent()` 早退，协调器对它跳过台账登记与结算；`BackgroundLedger::track_silent` 提供无任务监视；内存记录按父会话保留最近 20 条且从 `list_subagents` 过滤。

**Tech Stack:** Rust 2024、Cordis 插件、`agent-coordination-contracts`。

**Spec:** [子代理设计 §3.1.6.12](../../execution-and-scheduling/agent_coordination/subagent/14-status-and-todo.md)（行 44 静默 fork）

## 契约

```rust
pub enum RunMode { Sync, Background, Fork, SilentFork }

pub struct DispatchInput {
    pub run_mode: Option<RunMode>,   // 唯一形态请求
    // 删除 inherit_context: bool、ephemeral: bool
}

pub enum SubagentForm { Sync, Background, InheritFork, SilentFork }

pub enum DispatchResult {
    Sync(SyncResult),
    Background(BackgroundResult),
    Inherited(InheritedResult),
    SilentFork(SilentForkResult { agent_id }),
}
```

`Agent` 工具 schema 不变：`inherit_context = true → Fork`、`run_in_background = true → Background`、都没给 → `None`；工具永远不产生 `SilentFork`。

## 判定

- `SilentFork`：异步受理，只留内存记录，不需要任务运行时；嵌套层按异步规则拒绝（`NestedAsyncSubagentNotAllowed`）。
- `Fork`：后台不可用 → `BackgroundUnavailable`，否则 `InheritFork`。
- `Background` / `Sync` 与定义 `background` 的规则不变。

## 静默的四个跳过

1. 不写 `agent-<id>.meta.json`（派发时与终态都不写）；
2. 不登记任务（task-jobs 里没有这条）；
3. 不发 `task_notification`（无登记即无事件）；
4. 不写 `agent-<id>.ledger.json`（`persist_dispatch` 早退，终态不落盘）。

保留：内存派发记录（供 wait/get/terminate）、子会话与转录。

## 并发与保留

- 静默记录按父会话保留最近 20 条终态，淘汰最旧的；不淘汰未终态记录（并发上限 10 < 20）。
- `list_subagents` 过滤静默记录；`get_subagent_result` / `wait_subagents` / `terminate` 仍按 `agent_id` 命中。

## TODO

- `TODO(silent-result-summary)`：静默 fork 的子会话不写转录，`SubagentResult.summary` 受 `RESULT_MAX_CHARS` 截断后没有正文可回读；要完整正文需为该形态单独放宽上限或另存内存正文。
- `TODO(worktree-isolation)`：静默 fork 暂不处理 `isolation`，与继承型同口径。
- `TODO(silent-result-summary)`：`SubagentResult.summary` 受 `RESULT_MAX_CHARS` 截断，完整正文需读子会话转录。

## 验证

```sh
rustfmt --edition 2024 --check <改动的 .rs 文件>
cargo test -p codeagent-plugin-agent-coordination -p agent-coordination-contracts
python -B scripts/check_test_layout.py
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_ssot_layout.py
```

`cargo check --workspace` 受本机 MSVC 编译 `ring` 的 `cl D8050` 限制，交 CI 复跑。
