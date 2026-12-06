# Agent Loop 中止重设计 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用户中止一次运行时，Loop 立即停止等待工具调用并进入结算；会话里每个工具调用都有结果并写明请求被用户终止；句柄状态每次变化都发出事件；shell 进程在收到结束信号后立即被强制结束。

**Architecture:** 改动集中在 `agent-runtime` 的循环层（`loop_runtime`）和运行时层：工具等待与运行令牌取消赛跑，中止后每个调用由循环补写结果；轮次结算开始时向会话追加一条终止说明；中止后的结算写入共用一个 3 秒时限；句柄在状态变化并释放锁之后发出新的 `LoopStatusEvent`。事件类型定义在外部契约仓 CodeAgentContracts，本仓刷新依赖。执行器宽限期在 `bootstrap` 的装配处改为 0，执行器代码不动。

**Tech Stack:** Rust、tokio（`select!`、`time::timeout`）、Cordis 插件 SDK（`PluginRunContext::emit`、`Listener::sync`）、cargo git 依赖（CodeAgentContracts）、Python 3 标准库（e2e 驱动脚本）。

**Spec:** `docs/superpowers/specs/2026-12-07-agent-loop-abort-design.md`（下文简称“设计文档”，章节号均指它）。

## Global Constraints

- 设计文档是非目标的内容一律不做：steer、自动压缩的中止、扩展钩子的中止、修改 tool-runtime、区分“未启动/已中止”的调用、各工具自身的清理、修改客户端。
- 只有用户中止（运行令牌取消）会让循环停止等待工具。扩展请求停止、预算停止不触发取消令牌，工具照常运行到结束。
- 不在本仓修改 Cordis 框架；事件契约在独立仓 CodeAgentContracts 的 `agent-runtime-contracts` 中新增，本仓只刷新依赖（`cargo update`），不复制接口清单。
- 以下文案逐字使用，不得改写：
  - 被取消的工具结果：`The tool call was cancelled by the user before it completed. Any partial effects are unknown.`
  - 终止说明：`[Request interrupted by user]`
  - 终止说明的 `meta`：键 `agentInterrupted`，值 `user`
  - 客户端工具终态事件的文字保持 `operation was cancelled`（不改）。
  - 新事件名：`agent-runtime/loop-status`。
- 结算写入总时限 `3s`，从第一次结算写入开始计时；执行器宽限期 `5s` → `0`。
- 测试一律放在 crate 的 `tests/` 下（单元测试 `tests/unit/`，集成测试 `tests/<name>.rs`，辅助 `tests/support/`）；`src/` 里不新增测试，只沿用已有的 `#[cfg(test)] #[path]` 入口。提交前运行 `python -B scripts/check_test_layout.py`。
- 日志和操作记录属性里不得出现提示词、模型响应、工具参数与输出、HTTP 正文、本机绝对路径。
- 运行证据只写入 `tmp/`、`target/`、`e2e/runs/`。
- 提交前运行 `cargo check --workspace --all-targets --locked`。
- 只 `git add` 本任务涉及的文件。工作区里原有的未跟踪文件（`CLAUDE.MD`、`docs/master-build-failure-analysis-2026-12-05.md`、`docs/superpowers/plans/2026-12-04-loop-stop-logic.md`、`docs/superpowers/specs/2026-12-04-loop-stop-logic-design.md`、`nul`、`openspec/changes/...`）不要改动、不要提交。
- 新建或改写的中文文件使用 UTF-8 无 BOM；PowerShell 读中文用 `Get-Content -Encoding UTF8`，写文件用 `[System.IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding($false)))`。
- `e2e/` 目录通过 `.git/info/exclude` 忽略，只在本机使用；e2e 脚本和记录的改动不进 Git 提交。
- 本计划在分支 `refactor/agent-runtime-remove-conversation-history-cache` 上执行，每个任务一次提交，提交说明用 `feat(agent-runtime): ...` / `test(...)` / `docs(...)` 前缀。

## 文件结构

路径前缀 `P = crates/core/plugins/execution-and-scheduling/agent-runtime`。

| 文件 | 改动 | 所属任务 |
|---|---|---|
| CodeAgentContracts 仓 `crates/agent-runtime-contracts/src/services/execution_and_scheduling/loop_events.rs` | 新增 `LoopStatusEvent`、`LoopStatusNotification` | 1 |
| CodeAgentContracts 仓 `crates/agent-runtime-contracts/tests/execution_and_scheduling.rs` | 新事件的常量和类型测试 | 1 |
| 本仓 `Cargo.lock` | 刷新契约提交号 | 1 |
| `P/src/v2/loop_runtime/tool_execution_invoke.rs` | 等待工具时与取消赛跑；工具结果写入带时限 | 2、5 |
| `P/tests/unit/v2/loop_runtime/tool_execution_invoke.rs` | 替身增加“不返回 / 让出一次 / 记录丢弃”能力；单测 1–5 | 2 |
| `P/tests/loop_tool_batch.rs` | 不等待工具的集成测试；写入顺序测试（6） | 2、4 |
| `P/src/v2/loop_runtime/llm_request_invoke.rs` | 已取消结果的文字 | 3 |
| `P/tests/unit/v2/loop_runtime/session_messages.rs` | 文字断言；终止说明的单测；时限的单测 | 3、4、5 |
| `P/src/v2/loop_runtime/session_append_invoke.rs` | 终止说明的构造和写入；带时限的写入 | 4、5 |
| `P/src/v2/loop_runtime/engine.rs` | 轮次结算开始处写入终止说明 | 4、5 |
| `P/src/v2/loop_runtime/context.rs` | 结算写入的截止时刻；新增单测入口 | 5 |
| `P/src/v2/loop_runtime/handle.rs` | 状态变化时发出事件 | 6 |
| `P/src/v2/loop_runtime/mod.rs` | 导出新事件类型 | 6 |
| `P/tests/loop.rs` | 状态事件的集成测试 10–13 | 6 |
| `P/tests/support/session_recorder.rs` | 替身增加“写入前等待”能力 | 5 |
| `P/tests/loop_session_append.rs` | 终止说明的集成测试 7、8 | 4、5 |
| `crates/core/bootstrap/src/service/runtime_plugins/tools.rs` | `termination_grace` 改为 0 | 7 |
| `crates/core/plugins/tools-and-extensions/tool-shell/src/shell.rs` | 配置校验允许 0 宽限期 | 7 |
| `crates/core/plugins/tools-and-extensions/tool-shell/tests/shell_cancellation.rs` | 0 宽限期下取消立即结束进程 | 7 |
| `P/tests/unit/v2/loop_runtime/context.rs` | 结算时限的单测 | 5 |
| `docs/execution-and-scheduling/agent-loop-design.md` | 同步取消结算、结果文字、终止说明、结算时限、状态事件 | 2、3、4、5、6 |
| `e2e/run_e2e.py`、`e2e/README.md` | 时限改为 1 秒；核对会话末尾的工具结果和终止说明；记录无法构造的场景 | 8 |

任务顺序：1 → 2 → 3 → 4 → 5 → 6 → 7 → 8。任务 2、3、4、5、7、8 不依赖任务 1；如果契约仓暂时无法合入，可以先做这些任务，最后做 1 和 6。

---

## Task 1: 契约仓新增 `LoopStatusEvent`

**Files:**
- 修改：`D:\Projects\tmp\CodeAgentContracts\crates\agent-runtime-contracts\src\services\execution_and_scheduling\loop_events.rs`
- 修改：`D:\Projects\tmp\CodeAgentContracts\crates\agent-runtime-contracts\tests\execution_and_scheduling.rs`
- 修改（本仓）：`Cargo.lock`

设计文档 4.7 要求每次状态变化发出一个事件，并采用独立事件类型。契约仓是独立的 Git 依赖，本机检出在 `D:\Projects\tmp\CodeAgentContracts`（`origin` 为 `https://gitcode.com/rit-cac/CodeAgentContracts.git`，当前在 `master`）。

- [ ] **Step 1: 同步契约仓并建分支。** 在 `D:\Projects\tmp\CodeAgentContracts` 执行：

```powershell
git status --short          # 必须是干净的；有改动先停下并报告
git pull --ff-only
git switch -c feat/loop-status-event
```

- [ ] **Step 2: 写失败的测试。** 在 `tests/execution_and_scheduling.rs` 末尾追加，并在文件顶部的 `use` 区补一行导入：

```rust
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStatusEvent, LoopStatusNotification,
};
```

```rust
#[test]
fn loop_status_event_names_its_channel_and_keeps_both_states() {
    assert_eq!(LoopStatusEvent::NAME, "agent-runtime/loop-status");
    let notice = LoopStatusNotification {
        session_id: SessionId::from("session-1"),
        run_id: RunId::from("run-1"),
        previous: LoopStatus::Running,
        current: LoopStatus::Interrupting,
    };
    assert_eq!(notice.previous, LoopStatus::Running);
    assert_eq!(notice.current, LoopStatus::Interrupting);
}
```

- [ ] **Step 3: 运行测试，确认失败原因是类型不存在。**

```powershell
cargo test -p agent-runtime-contracts --test execution_and_scheduling
```

预期：编译错误，`LoopStatusEvent`、`LoopStatusNotification` 未找到。

- [ ] **Step 4: 新增事件类型。** 在 `loop_events.rs` 中，`LoopStageNotification` 的定义之后、`pub enum LoopStage` 之前插入：

```rust
/// Loop 句柄状态每次变化的通知。它与阶段事件是两个事件类型，监听阶段事件的代码不需要修改。
pub struct LoopStatusEvent;

impl Event for LoopStatusEvent {
    const NAME: &'static str = "agent-runtime/loop-status";
    type Args = LoopStatusNotification;
    type Output = ();
}

/// 一次状态变化：变更前后的状态，以及它所属的会话和运行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopStatusNotification {
    pub session_id: SessionId,
    pub run_id: RunId,
    /// 变更前的状态。
    pub previous: LoopStatus,
    /// 变更后的状态。
    pub current: LoopStatus,
}
```

同时把文件顶部的 `use crate::execution_and_scheduling::{...}` 补上 `LoopStatus`（按字母序放在 `LoopStage` 相关名字之后的位置即可，保持 rustfmt 的排序）。

- [ ] **Step 5: 运行测试。** 同 Step 3 的命令。预期：新测试通过，原有测试全部通过。再运行 `cargo fmt -p agent-runtime-contracts` 和 `cargo clippy -p agent-runtime-contracts --all-targets`（如果该仓的 CI 使用 clippy），确认无新增告警。

- [ ] **Step 6: 提交并合入。**

```powershell
git add crates/agent-runtime-contracts/src/services/execution_and_scheduling/loop_events.rs crates/agent-runtime-contracts/tests/execution_and_scheduling.rs
git commit -m "feat(agent-runtime-contracts): add LoopStatusEvent for loop status changes"
git push -u origin feat/loop-status-event
```

然后按该仓的惯例把分支合入 `master`（历史记录是 PR 合并，例如 `!34 merge ... into master`）。合入后记录 `master` 的提交号：

```powershell
git switch master
git pull --ff-only
git log --oneline -1
```

如果当前账号没有推送或合并权限：不要停在半成品状态。在本仓根 `Cargo.toml` 末尾临时加入 `[patch."https://gitcode.com/rit-cac/CodeAgentContracts.git"]`，把 `agent-runtime-contracts` 指向本地检出的路径（AGENTS.md 允许本机联调临时使用 `[patch]`），继续后面的任务，并在最终汇报里写明“契约变更待合入、`[patch]` 未提交”。`[patch]` 只存在于工作区，不得提交。

- [ ] **Step 7: 在本仓刷新依赖。** 回到 `D:\Projects\tmp\CodeAgentCore`：

```powershell
git pull --ff-only    # 仅当上一步走了本地 patch 路线时跳过
cargo update -p agent-runtime-contracts
Select-String -Path Cargo.lock -Pattern 'CodeAgentContracts.git#' | Select-Object -First 1
```

预期：`Cargo.lock` 里的契约提交号变成 Step 6 记录的提交号。由于所有契约 crate 共用同一个 git 来源，这次更新会把它们一起刷新到同一个提交；`origin/master` 在改动前的提交号（`8a6f214`）与锁文件一致，所以本次只会带入这一个新提交。如果锁文件带入了其他提交，在汇报里列出来。

- [ ] **Step 8: 编译确认。**

```powershell
cargo check --workspace --all-targets --locked
```

预期：通过。

- [ ] **Step 9: 提交。**

```powershell
git add Cargo.lock
git commit -m "chore(deps): refresh CodeAgentContracts for LoopStatusEvent"
```

---

## Task 2: 中止时循环停止等待工具

**Files:**
- 修改：`P/src/v2/loop_runtime/tool_execution_invoke.rs`
- 修改：`P/tests/unit/v2/loop_runtime/tool_execution_invoke.rs`
- 修改：`P/tests/loop_tool_batch.rs`
- 修改：`docs/execution-and-scheduling/agent-loop-design.md`（6.4「取消结算」）

**Interfaces:**
- `BatchRunner::invoke_or_cancel(&self, call: ToolPreparedCall) -> ToolResult`（新增，私有）：执行一个调用；进入前令牌已取消时不调用运行时，结果为 `Cancelled`；执行期间令牌取消时释放工具 future，结果为 `Cancelled`；工具先返回时保留真实结果。
- `BatchRuntime` trait 不变。

设计文档 4.2：受理中止后循环立即停止等待工具，直接丢弃工具 future。被丢弃和未开始的调用都记为 `ToolResult::Cancelled`。

- [ ] **Step 1: 给替身增加三个能力。** 在 `P/tests/unit/v2/loop_runtime/tool_execution_invoke.rs` 的 `ScriptedRuntime` 中增加字段，并修改 `new`、`invoke`：

```rust
struct ScriptedRuntime {
    // ...原有字段...
    /// 执行一直不返回的调用；循环只能靠取消结束对它们的等待。
    hanging: Vec<String>,
    /// 执行时先让出一次再返回的调用；用来构造“工具结果和取消几乎同时就绪”。
    yielding: Vec<String>,
    /// 执行在返回之前被释放的调用，按释放的先后。
    dropped: Mutex<Vec<String>>,
}
```

`new` 里补 `hanging: Vec::new(), yielding: Vec::new(), dropped: Mutex::new(Vec::new())`。在 `with_exclusive` 之后增加两个链式构造方法和一个读取方法：

```rust
    /// 让 `ids` 里的调用执行时一直不返回。
    fn with_hanging(mut self, ids: &[&str]) -> Self {
        self.hanging = ids.iter().map(|id| (*id).to_owned()).collect();
        self
    }

    /// 让 `ids` 里的调用执行时先让出一次，再返回成功。
    fn with_yielding(mut self, ids: &[&str]) -> Self {
        self.yielding = ids.iter().map(|id| (*id).to_owned()).collect();
        self
    }

    /// 返回在返回之前被释放的调用标识，按释放的先后。
    fn dropped(&self) -> Vec<String> {
        self.dropped.lock().unwrap().clone()
    }
```

把 `invoke` 的实现替换为：

```rust
    fn invoke<'a>(
        &'a self,
        call: ToolPreparedCall,
    ) -> Pin<Box<dyn Future<Output = ToolResult> + Send + 'a>> {
        Box::pin(async move {
            let id = call.data().call().call_id.to_string();
            self.invoked.lock().unwrap().push(id.clone());
            // 正常返回前解除；只有在返回之前被释放的执行才会留下记录。
            let mut guard = DropFlag {
                id: id.clone(),
                dropped: &self.dropped,
                armed: true,
            };
            if self.hanging.iter().any(|hanging| hanging == &id) {
                std::future::pending::<()>().await;
            }
            if self.yielding.iter().any(|yielding| yielding == &id) {
                tokio::task::yield_now().await;
            }
            guard.armed = false;
            ToolResult::Completed(format!("done:{id}"))
        })
    }
```

在 `impl BatchRuntime for ScriptedRuntime` 之前增加：

```rust
/// 一次执行被释放时把调用记为“已丢弃”。正常返回前把 `armed` 置为假，所以只有
/// 在返回之前被释放的执行才会留下记录。
struct DropFlag<'a> {
    /// 被丢弃的调用标识。
    id: String,
    /// 记录丢弃的列表。
    dropped: &'a Mutex<Vec<String>>,
    /// 为真时释放会留下记录。
    armed: bool,
}

impl Drop for DropFlag<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.dropped.lock().unwrap().push(self.id.clone());
        }
    }
}
```

- [ ] **Step 2: 写失败的单元测试。** 在该测试文件末尾追加：

```rust
/// 等到替身收到第一次执行后取消本次运行。
async fn cancel_after_first_invoke(runtime: &ScriptedRuntime, ctx: &LoopContext) {
    while runtime.invoked().is_empty() {
        tokio::task::yield_now().await;
    }
    ctx.input.cancellation.cancel();
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个可并行调用，第一个的执行一直不返回；它开始执行后取消本次运行。
/// 2. 确认循环不再等待第一个调用：它的执行被丢弃，三个调用都记为已取消，后两个没有被调用。
#[tokio::test]
async fn ut_cancellation_stops_waiting_for_a_running_parallel_call() {
    let runtime = ScriptedRuntime::new("").with_hanging(&["a"]);
    let ctx = context_with_three_calls();

    let (results, ()) = tokio::join!(
        run_batch(&runtime, &ctx),
        cancel_after_first_invoke(&runtime, &ctx)
    );

    assert_eq!(runtime.invoked(), ["a"], "no call is invoked after the cancel");
    assert_eq!(runtime.dropped(), ["a"], "the running call is dropped");
    assert_eq!(results, vec![ToolResult::Cancelled; 3]);
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个必须独占的调用，第一个的执行一直不返回；它开始执行后取消本次运行。
/// 2. 确认循环不再等待第一个调用，后两个调用没有被准备，三个调用都记为已取消。
#[tokio::test]
async fn ut_cancellation_stops_waiting_for_a_running_sequential_call() {
    let runtime = ScriptedRuntime::new("").with_exclusive(&["a"]).with_hanging(&["a"]);
    let ctx = context_with_three_calls();

    let (results, ()) = tokio::join!(
        run_batch(&runtime, &ctx),
        cancel_after_first_invoke(&runtime, &ctx)
    );

    assert_eq!(runtime.prepared(), ["a"]);
    assert_eq!(runtime.invoked(), ["a"]);
    assert_eq!(runtime.dropped(), ["a"]);
    assert_eq!(results, vec![ToolResult::Cancelled; 3]);
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个可并行调用，第一个执行时让出一次；它让出后取消本次运行，所以它的结果和取消
///    几乎同时就绪。
/// 2. 确认第一个调用保留工具的真实结果，后两个调用记为已取消，没有任何执行被丢弃。
#[tokio::test]
async fn ut_a_result_ready_together_with_the_cancel_keeps_the_real_result() {
    let runtime = ScriptedRuntime::new("").with_yielding(&["a"]);
    let ctx = context_with_three_calls();

    let (results, ()) = tokio::join!(
        run_batch(&runtime, &ctx),
        cancel_after_first_invoke(&runtime, &ctx)
    );

    assert_eq!(runtime.invoked(), ["a"]);
    assert_eq!(runtime.dropped(), Vec::<String>::new());
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            ToolResult::Cancelled,
            ToolResult::Cancelled
        ]
    );
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个可并行调用；执行之前扩展要求停止本次运行（没有触发取消令牌）。
/// 2. 确认停止不会让循环放弃工具：三个调用都运行到结束并保留真实结果。
#[tokio::test]
async fn ut_an_extension_stop_does_not_abandon_the_running_calls() {
    let runtime = ScriptedRuntime::new("");
    let mut ctx = context_with_three_calls();
    ctx.stop(StopReason::Requested("extension".into()));

    let results = run_batch(&runtime, &ctx).await;

    assert_eq!(runtime.invoked(), ["a", "b", "c"]);
    assert_eq!(runtime.dropped(), Vec::<String>::new());
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            ToolResult::Completed("done:b".into()),
            ToolResult::Completed("done:c".into())
        ]
    );
}
```

- [ ] **Step 3: 运行单元测试，确认前三个失败。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib ut_cancellation ut_a_result_ready ut_an_extension_stop
```

预期：`ut_cancellation_*` 两个测试挂住直到 tokio 测试超时或被手动中止（循环在等一直不返回的调用）；`ut_a_result_ready_*` 失败，因为当前实现先等工具再处理取消，三个结果都是 `Completed`；`ut_an_extension_stop_*` 通过（它保护不变的行为）。如果挂住，用 `Ctrl+C` 结束后继续。

- [ ] **Step 4: 实现等待与取消赛跑。** 在 `tool_execution_invoke.rs` 中：

1. 把 `run_one` 替换为：

```rust
    /// 执行一个准备结果，把结果写进下标为 `index` 的槽位。
    ///
    /// 已有结果的调用在准备时就已经写入了结果，这里什么也不做。待执行的调用经
    /// [`Self::invoke_or_cancel`] 执行：运行被取消时不再等待它，结果记为已取消。
    async fn run_one(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        index: usize,
        slot: &PreparedSlot<ToolPreparedCall>,
    ) {
        let PreparedSlot::Runnable { call, .. } = slot else {
            return;
        };
        let result = self.invoke_or_cancel(call.clone()).await;
        self.record(slots, index, result);
    }

    /// 执行一个调用，返回它的结果；本次运行被取消时不再等待它。
    ///
    /// 进入之前令牌已经取消时，不调用工具运行时，这个调用按“没有开始”记为已取消。
    /// 执行期间令牌取消时，释放工具调用的 future 并记为已取消：工具体之后的收尾由
    /// 工具运行时和工具自己负责，循环不等它。两个分支同时就绪时保留工具的真实结果，
    /// 所以先轮询工具调用，再等待取消。
    ///
    /// 只有用户中止会取消令牌。扩展要求停止或预算用尽只登记停止原因，这里的等待
    /// 不受影响，工具仍然运行到结束。
    async fn invoke_or_cancel(&self, call: ToolPreparedCall) -> ToolResult {
        if self.ctx.is_cancelled() {
            return ToolResult::Cancelled;
        }
        let mut invoke = self.runtime.invoke(call);
        tokio::select! {
            biased;
            result = &mut invoke => result,
            () = self.ctx.cancelled() => ToolResult::Cancelled,
        }
    }
```

2. `run_parallel` 里把 `self.runtime.invoke(call).await` 改为 `self.invoke_or_cancel(call).await`，并把文档注释改为：

```rust
    /// 同时执行一批已经准备好的调用，等它们全部返回。
    ///
    /// 待执行的调用一起放行；已有结果的调用不需要执行。每个调用的结果带着它在批次里的
    /// 位置返回，全部返回之后才写进各自的槽位，等待期间不持有任何锁。运行被取消时
    /// 每个还在执行的调用都按 [`Self::invoke_or_cancel`] 记为已取消，整批随即返回。
```

3. `run_prepared_in_order` 的文档注释第二段改为：

```rust
    /// `first_index` 是这批调用里第一个调用的下标。已经准备好的调用逐个经
    /// [`Self::run_one`] 执行：运行被取消后，还没有开始的调用不再调用工具运行时，
    /// 正在执行的调用不再等待，各记为已取消。
```

- [ ] **Step 5: 运行单元测试，确认全部通过。** 同 Step 3 的命令。预期：4 个测试全部通过，耗时都在 1 秒以内。

- [ ] **Step 6: 运行该文件的其余单元测试。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib tool_execution_invoke
```

预期：全部通过（原有的 4 个用例不涉及取消，行为不变）。

- [ ] **Step 7: 写集成测试。** 在 `P/tests/loop_tool_batch.rs` 末尾追加（`WAIT`、`wait_started`、`start`、`engine_with_tools`、`tool_then_answer`、`SeenResults` 都是该文件已有的辅助）：

```rust
/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回一个独占调用；它开始执行后中止运行，并且一直不放行它。
/// 2. 确认循环没有等待这个调用：运行在 1 秒内以已中断结束，这个调用记为已取消。
#[tokio::test]
async fn sdv_abort_does_not_wait_for_a_running_call() {
    let seen = SeenResults::default();
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "solo")], seen.clone()),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 1).await;
    handle.abort();
    // 不放行 a：循环只能靠取消结束对它的等待。
    let report = tokio::time::timeout(std::time::Duration::from_secs(1), running.report())
        .await
        .expect("the loop waited for the running call after the abort")
        ;

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        running.results().turns()[0],
        [ToolResult::Cancelled],
        "the abandoned call is answered as cancelled"
    );
    assert_eq!(fake.ended_ids(), Vec::<String>::new());
}
```

- [ ] **Step 8: 运行集成测试。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_batch
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_states
```

预期：新测试通过。原有的中止类用例（`sdv_abort_during_a_parallel_batch_answers_every_call`、`sdv_abort_during_a_sequential_batch_answers_every_call`、`sdv_abort_after_preparation_cancels_prepared_calls_without_running_them`、`sdv_a_call_cancelled_before_it_starts_is_reported_as_cancelled`、`sdv_calls_cancelled_before_they_run_publish_an_error_state`）保持通过：它们在中止之后调用的 `fake.release(...)` 现在没有等待者，断言的结果不变。特别确认 `sdv_a_call_cancelled_before_it_starts_is_reported_as_cancelled`：准备阶段（含等待审批）不与取消赛跑，仍由工具运行时按取消结算，`fake.events_of("b")` 仍是 `[Prepared, Settled]`。

- [ ] **Step 9: 同步设计文档。** 在 `docs/execution-and-scheduling/agent-loop-design.md` 的「取消结算」小节，把四条列表替换为：

```markdown
- 已经返回的调用保留它原来的结果。
- 正在执行的调用不再等待：运行被取消时，循环释放这次调用的等待并记为 `Cancelled`。工具体之后的收尾由 Tool Runtime 和工具自己负责，循环不等它，也不把调用放进独立任务继续运行。
- 取消之后还没有开始的调用不再调用 Tool Runtime，各记为 `Cancelled`。
- 工具结果和取消同时就绪时，保留工具的真实结果。
```

紧随其后的段落（“取消只有一个来源……”）保持不变，它在本次实现后依然成立。

- [ ] **Step 10: 提交。**

```powershell
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/tool_execution_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs docs/execution-and-scheduling/agent-loop-design.md
git commit -m "feat(agent-runtime): stop waiting for tool calls when the run is aborted"
```

---

## Task 3: 已取消的工具结果说明

**Files:**
- 修改：`P/src/v2/loop_runtime/llm_request_invoke.rs`（`result_text`）
- 修改：`P/tests/unit/v2/loop_runtime/session_messages.rs`（`results_without_text_use_a_fixed_description`）
- 修改：`docs/execution-and-scheduling/agent-loop-design.md`（6.4「取消与拒绝的区分」一段）

**Interfaces:**
- 产出：`pub(super) const CANCELLED_RESULT_TEXT: &str`（`llm_request_invoke.rs`）；`result_text(&ToolResult::Cancelled)` 返回它。Task 4 的集成测试用它核对会话里的工具结果文字。

设计文档 4.4：被取消的调用在会话里写成出错的工具结果，文字写明调用被用户终止、可能已经做了一部分。

- [ ] **Step 1: 把单元测试的期望文字换成新文案。** 在 `session_messages.rs` 的 `results_without_text_use_a_fixed_description` 里，把这一行：

```rust
        (ToolResult::Cancelled, "tool call cancelled"),
```

替换为：

```rust
        (
            ToolResult::Cancelled,
            "The tool call was cancelled by the user before it completed. Any partial effects are unknown.",
        ),
```

- [ ] **Step 2: 运行测试，确认它因为文字不符而失败。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib session_messages
```

预期：`results_without_text_use_a_fixed_description` 失败，断言信息里左边是新文案、右边是 `tool call cancelled`；其余测试通过。

- [ ] **Step 3: 把文案提成常量并使用它。** 在 `llm_request_invoke.rs` 的 `result_text` 之前增加常量，并把 `ToolResult::Cancelled` 那一支改为返回它：

```rust
/// 已取消的工具调用写入会话、交给模型的固定说明。
///
/// 后半句提示模型：工具可能已经做了一部分（例如文件写了一半），结果未知。
pub(super) const CANCELLED_RESULT_TEXT: &str =
    "The tool call was cancelled by the user before it completed. Any partial effects are unknown.";

/// 把工具结果转成可以交给模型、也可以写入会话的文字。
/// 结果带文字时原样返回；取消按 [`CANCELLED_RESULT_TEXT`] 返回，跳过和结果未知按固定说明返回。
pub(super) fn result_text(result: &ToolResult) -> &str {
    match result {
        ToolResult::Completed(text) | ToolResult::Failed(text) | ToolResult::Rejected(text) => text,
        ToolResult::Cancelled => CANCELLED_RESULT_TEXT,
        ToolResult::Skipped => "tool call skipped",
        ToolResult::OutcomeUnknown => "tool outcome unknown",
    }
}
```

- [ ] **Step 4: 运行单元测试。** 同 Step 2 的命令。预期：全部通过。

- [ ] **Step 5: 运行涉及已取消结果的集成测试，确认没有断言写死了旧文字。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_batch
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_states
cargo test -p codeagent-plugin-agent-runtime --test loop_session_append
```

预期：全部通过。如果有测试断言了 `tool call cancelled`，把它改成 `CANCELLED_RESULT_TEXT` 的内容（集成测试不能访问这个私有常量，直接写字面量）。

- [ ] **Step 6: 同步设计文档。** 在 `agent-loop-design.md` 里找到这一句（6.4「取消与拒绝的区分」一段的末尾）：

```markdown
交给模型的文字，`Cancelled` 是固定说明 `tool call cancelled`，`Rejected` 是 Tool Runtime 的错误说明。
```

替换为：

```markdown
交给模型的文字，`Cancelled` 是固定说明 `The tool call was cancelled by the user before it completed. Any partial effects are unknown.`，后半句提示模型这次调用可能已经做了一部分；`Rejected` 是 Tool Runtime 的错误说明。
```

- [ ] **Step 7: 提交。**

```powershell
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/llm_request_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/session_messages.rs docs/execution-and-scheduling/agent-loop-design.md
git commit -m "feat(agent-runtime): say when a tool call was cancelled by the user"
```

---

## Task 4: 轮次结算开始时写入终止说明

**Files:**
- 修改：`P/src/v2/loop_runtime/session_append_invoke.rs`
- 修改：`P/src/v2/loop_runtime/engine.rs`（`finalize`）
- 修改：`P/tests/unit/v2/loop_runtime/session_messages.rs`
- 修改：`P/tests/loop_tool_batch.rs`
- 修改：`P/tests/loop_session_append.rs`
- 修改：`docs/execution-and-scheduling/agent-loop-design.md`（Finalize 一节）

**Interfaces:**
- 消费：Task 3 的 `CANCELLED_RESULT_TEXT` 文案（集成测试按字面量核对）。
- 产出：`pub(super) const INTERRUPTION_NOTICE: &str`、`pub(super) fn interruption_message() -> Message`、`async fn LoopEngine::append_interruption_notice(&self, ctx: &mut LoopContext)`。Task 5 把其中的写入换成带时限的写入，函数签名不变。

设计文档 4.4：只要本次运行是被用户中止的，就在轮次结算开始时向会话追加一条终止说明，排在所有工具结果之后；该轮记为未成功，运行结果为“被中断”。

- [ ] **Step 1: 写失败的单元测试。** 在 `session_messages.rs` 末尾（`describe_result` 之前）追加：

```rust
/// 终止说明是一条合成的用户消息：会落盘、客户端能收到，并带有 `agentInterrupted` 标记。
#[test]
fn interruption_notice_is_a_synthesized_user_message_marked_for_clients() {
    let message = interruption_message();

    assert!(matches!(message.role, MessageRole::User));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert_eq!(describe(&message), ["text:[Request interrupted by user]"]);
    assert!(message.synthesized, "it is written by the loop, not typed by the user");
    assert!(message.is_persist, "the next request after a restart still sees it");
    assert!(!message.is_mute, "the client receives it");
    assert_eq!(
        message.meta.get("agentInterrupted"),
        Some(&serde_json::json!("user"))
    );
    assert!(message.id.0.is_empty(), "the session service assigns the ID");
}
```

- [ ] **Step 2: 运行测试，确认失败原因是函数不存在。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib session_messages
```

预期：编译失败，错误为 `cannot find function interruption_message in this scope`。

- [ ] **Step 3: 实现终止说明的构造和写入。** 在 `session_append_invoke.rs` 的 `user_message` 之后增加：

```rust
/// 用户中止一次运行后写进会话的终止说明。
pub(super) const INTERRUPTION_NOTICE: &str = "[Request interrupted by user]";

/// 构造终止说明：一条合成的用户消息，带 `agentInterrupted` 标记。
///
/// 角色是用户，组装模型请求时按用户消息发送，与仓内压缩摘要的写法一致；
/// `synthesized` 标明它不是用户输入的，`meta` 供客户端和导出识别。
pub(super) fn interruption_message() -> Message {
    let mut message = user_message(INTERRUPTION_NOTICE);
    message.synthesized = true;
    message.meta.insert(
        "agentInterrupted".to_owned(),
        Value::String("user".to_owned()),
    );
    message
}
```

在文件顶部 `impl LoopEngine { ... }`（`append_user_input` 所在的 impl 块）的末尾增加：

```rust
    /// 运行被用户中止时，在轮次结算开始处把终止说明写进会话。
    ///
    /// 没有会话服务时什么也不做。写入失败记为结算阶段的错误，运行照常结束。
    pub(super) async fn append_interruption_notice(&self, ctx: &mut LoopContext) {
        let interrupted = ctx.stop.lock().unwrap().interrupted();
        if !interrupted {
            return;
        }
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let sessions = match session_service(plugin_ctx) {
            Ok(sessions) => sessions,
            Err((reason, error)) => {
                let message = format!("the interruption notice was not written: {error}");
                ctx.record_error(ErrorPhase::Finalize, reason, message);
                return;
            }
        };
        let Some(sessions) = sessions else {
            return;
        };
        if let Err(error) = append_message(&sessions, &ctx.input.session_id, interruption_message()).await {
            let message = format!("the interruption notice was not written: {error}");
            ctx.record_error(ErrorPhase::Finalize, LoopErrorReason::HandlerFailed, message);
        }
    }
```

- [ ] **Step 4: 运行单元测试。** 同 Step 2 的命令。预期：全部通过。

- [ ] **Step 5: 写两个失败的集成测试。** 在 `loop_tool_batch.rs` 末尾追加（`engine_with_tools`、`tool_then_answer`、`start`、`wait_started`、`SeenResults`、`outline`、`WAIT` 都是该文件已有的辅助）：

```rust
/// SDV for `LoopEngine::finalize`
///
/// # Brief
/// 1. 模型返回一个独占调用；它开始执行后中止运行，并且一直不放行它。
/// 2. 确认会话里先写被取消的工具结果，再写终止说明；该轮记为未成功，运行结果为被中断。
#[tokio::test]
async fn sdv_an_aborted_run_writes_tool_results_then_the_interruption_notice() {
    let seen = SeenResults::default();
    let (_host, engine, fake, sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "solo")], seen),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 1).await;
    handle.abort();
    let report = tokio::time::timeout(WAIT, running.report())
        .await
        .expect("the loop waited for the running call after the abort");

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(!report.turns[0].succeeded, "an interrupted turn did not succeed");
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline,
        [
            "User:text",
            "Assistant:use:a",
            "Tool:result:a:true",
            "User:text",
        ],
        "the cancelled result is written first and the notice last"
    );

    let messages = sessions.appended();
    let MessageBlock::ToolResult {
        content,
        is_error,
        ..
    } = &messages[2].content[0]
    else {
        panic!("the third message is the tool result of call a");
    };
    assert_eq!(is_error, &true);
    assert_eq!(
        content,
        &serde_json::json!(
            "The tool call was cancelled by the user before it completed. Any partial effects are unknown."
        )
    );

    let notice = messages.last().expect("the interruption notice is written");
    assert!(matches!(notice.role, MessageRole::User));
    let [MessageBlock::Text(text)] = notice.content.as_slice() else {
        panic!("the notice is one text block");
    };
    assert_eq!(text, "[Request interrupted by user]");
    assert!(notice.synthesized && notice.is_persist && !notice.is_mute);
    assert_eq!(
        notice.meta.get("agentInterrupted"),
        Some(&serde_json::json!("user"))
    );
}
```

在该文件顶部的 `use` 区，把这一行：

```rust
use model_access_contracts::inference::{Chunk, ContentBlock, LlmRuntimeApi, MessageContent};
```

改成下面两行（文件里原来只在 `outline` 函数内导入了 `MessageBlock`）：

```rust
use context_management_contracts::session::{MessageBlock, MessageRole};
use model_access_contracts::inference::{Chunk, ContentBlock, LlmRuntimeApi, MessageContent};
```

并把 `outline` 函数体第一行的 `use context_management_contracts::session::MessageBlock;` 删掉。

再在 `loop_session_append.rs` 末尾追加两个函数：

```rust
/// 模型请求一直不返回：它开始后通知测试，然后等待运行被取消。
fn waiting_model(started: Arc<tokio::sync::Notify>) -> impl LlmRuntimeApi + 'static {
    TestModel(move |_| {
        let started = started.clone();
        Ok(prepared(move |call| {
            futures_util::stream::once(async move {
                started.notify_one();
                call.signal.cancelled().await;
                Chunk::Finish(Err(core_contracts::ErrorCategory::Cancelled.into()))
            })
            .boxed()
        }))
    })
}

/// 模型生成期间被中止：没有工具结果，会话里只多一条终止说明。
#[tokio::test]
async fn an_abort_during_model_generation_writes_only_the_interruption_notice() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (plugin_ctx, sessions) = loop_with_sessions(waiting_model(started.clone())).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running: Arc<dyn LoopHandle> = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the aborted run did not end")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(!report.turns[0].succeeded);
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(outline, ["User:text", "User:text"]);
}
```

- [ ] **Step 6: 运行两个集成测试，确认它们因为缺少终止说明而失败。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_batch sdv_an_aborted_run_writes
cargo test -p codeagent-plugin-agent-runtime --test loop_session_append an_abort_during_model_generation
```

预期：都编译通过并失败在 `outline` 的断言上，实际序列分别是 `["User:text", "Assistant:use:a", "Tool:result:a:true"]` 和 `["User:text"]`。

- [ ] **Step 7: 在轮次结算开始处写入终止说明。** 在 `engine.rs` 的 `finalize` 里，把扩展的结算钩子循环结束之后、`ctx.current_turn.summary.finalize_complete = complete;` 之前，插入一行：

```rust
        self.append_interruption_notice(ctx).await;
```

改完后这一段是：

```rust
        let mut complete = true;
        for ext in &self.extensions {
            if let Err(e) = ext.finalize(ctx).await {
                ctx.record_error(ErrorPhase::Finalize, LoopErrorReason::FinalizeIncomplete, e);
                complete = false;
            }
        }
        // 放在扩展钩子之后：在钩子里才被受理的中止（见 tests/loop.rs 的
        // `late_abort_in_finalize_returns_interrupted`）同样要留下终止说明。
        self.append_interruption_notice(ctx).await;
        ctx.current_turn.summary.finalize_complete = complete;
```

- [ ] **Step 8: 运行集成测试。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_batch
cargo test -p codeagent-plugin-agent-runtime --test loop_session_append
cargo test -p codeagent-plugin-agent-runtime --test loop
```

预期：全部通过。`loop.rs` 里的 `abort_finalizes_the_turn_and_seals_the_handle`、`late_abort_in_finalize_returns_interrupted` 没有会话服务，不会写终止说明，断言不变。

- [ ] **Step 9: 同步设计文档。** 在 `agent-loop-design.md` 的 Finalize 一节，找到这一行：

```markdown
Finalize 不负责自动压缩上下文、启动下一次模型请求、启动工具、持久化 Session 或启动下一个 Loop。
```

在它后面增加一段：

```markdown
**中止后的终止说明。** 运行被用户中止时，Finalize 在扩展的结算钩子返回之后、预算检查之前，向会话追加一条终止说明：角色为用户，内容是 `[Request interrupted by user]`，`synthesized` 为真，`kind` 为对话，落盘，不静音，`meta` 里带 `agentInterrupted`（值为 `user`）。它排在所有工具结果之后；之后如果有排队的新输入，新输入排在它后面。没有会话服务时不写；写入失败记为结算阶段的错误（`HandlerFailed`），运行仍然以“被中断”结束。
```

- [ ] **Step 10: 提交。**

```powershell
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/session_messages.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_session_append.rs docs/execution-and-scheduling/agent-loop-design.md
git commit -m "feat(agent-runtime): write an interruption notice when the user aborts a run"
```

---

## Task 5: 中止后的结算写入共用 3 秒时限

**Files:**
- 修改：`P/src/v2/loop_runtime/context.rs`
- 修改：`P/src/v2/loop_runtime/session_append_invoke.rs`
- 修改：`P/src/v2/loop_runtime/tool_execution_invoke.rs`（`tool_execution` 里的调用处）
- 修改：`P/tests/support/session_recorder.rs`
- 修改：`P/tests/unit/v2/loop_runtime/session_messages.rs`
- 新建：`P/tests/unit/v2/loop_runtime/context.rs`
- 修改：`P/tests/loop_session_append.rs`、`P/tests/loop_tool_batch.rs`
- 修改：`docs/execution-and-scheduling/agent-loop-design.md`（6.4）

**Interfaces:**
- 产出：`pub(super) const SETTLEMENT_TIMEOUT: Duration`（`context.rs`）；`LoopContext::settle_budget(&mut self) -> Option<Duration>`。
- 签名变更：`append_tool_results(ctx: &mut LoopContext, sessions: Option<&ServiceRef<SessionService>>, calls: &[ContentBlock], results: &[ToolResult]) -> Result<(), String>`。
- 新增私有：`async fn append_settling(ctx: &mut LoopContext, sessions: &ServiceRef<SessionService>, message: Message) -> Result<(), String>`。
- 测试辅助：`RecordingSessions::delay_appends(&self, delay: Duration)`。

设计文档 4.5：中止之后的结算写入（补写的工具结果和终止说明）共用 3 秒总时限，从第一次结算写入开始计时；超时后剩下的写入跳过并按现有方式记错，运行继续结束。正常运行时的写入不受影响。

- [ ] **Step 1: 给会话替身增加“写入前等待”。** 在 `session_recorder.rs` 的 `RecordingState` 里增加一个字段：

```rust
    /// 每次追加之前先等待这么久；为零时不等待。
    delay: std::sync::Mutex<std::time::Duration>,
```

在 `Default for RecordingSessions` 的 `RecordingState { ... }` 里补 `delay: std::sync::Mutex::new(std::time::Duration::ZERO),`。在 `impl RecordingSessions` 的 `refuse_appends_after` 之后增加：

```rust
    /// 让之后的每次追加先等待 `delay`，用于检验写入超过时限时的结算。
    pub fn delay_appends(&self, delay: std::time::Duration) {
        *self.state.delay.lock().unwrap() = delay;
    }
```

在 `append_message` 的 `Box::pin(async move {` 之后、读取 `written` 之前插入：

```rust
            let delay = *self.state.delay.lock().unwrap();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
```

- [ ] **Step 2: 写失败的单元测试。** 新建 `P/tests/unit/v2/loop_runtime/context.rs`：

```rust
use super::*;
use core_contracts::CancellationToken;

/// 创建一个使用给定取消令牌的上下文。
fn context(cancellation: &CancellationToken) -> LoopContext {
    LoopContext::for_test(
        LoopInput {
            runtime_id: "runtime".into(),
            session_id: "session".into(),
            agent_instance_id: "instance".into(),
            submission_id: "submission".into(),
            run_id: "run".into(),
            prompt: Prompt::text("test"),
            agent_context: Default::default(),
            cancellation: cancellation.clone(),
        },
        LoopLimits::default(),
    )
}

/// 没有被取消的运行，结算写入不受时限约束。
#[test]
fn settlement_writes_are_not_limited_until_the_run_is_cancelled() {
    let mut ctx = context(&CancellationToken::new());

    assert_eq!(ctx.settle_budget(), None);
}

/// 取消之后的结算写入共用一个时限，它从第一次写入开始计时，之后的写入不会重新计时。
#[test]
fn settlement_writes_share_one_time_limit_started_at_the_first_write() {
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let mut ctx = context(&cancellation);

    let first = ctx.settle_budget().expect("a cancelled run settles under a time limit");
    assert!(
        first <= SETTLEMENT_TIMEOUT && first > SETTLEMENT_TIMEOUT - std::time::Duration::from_secs(1),
        "the first write gets nearly the whole time limit: {first:?}"
    );
    assert!(
        ctx.settle_budget().unwrap() <= first,
        "a later write must not start a new time limit"
    );
}

/// 时限用完之后，后面的写入不再分到时间。
#[test]
fn settlement_writes_get_no_time_once_the_time_limit_has_passed() {
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let mut ctx = context(&cancellation);
    ctx.settle_deadline = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));

    assert_eq!(ctx.settle_budget(), Some(std::time::Duration::ZERO));
}
```

在 `context.rs` 文件末尾（`impl LoopContext { ... }` 之后）增加单元测试入口：

```rust
#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/context.rs"]
mod context_tests;
```

- [ ] **Step 3: 运行单元测试，确认失败原因是方法和常量不存在。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib context_tests
```

预期：编译失败，错误里出现 `no function named settle_budget` 和 `cannot find value SETTLEMENT_TIMEOUT`。

- [ ] **Step 4: 实现结算时限。** 在 `context.rs` 的 `use` 之后、`CurrentTurn` 之前增加常量：

```rust
/// 中止之后结算写入（补写的工具结果和终止说明）的总时限，从第一次结算写入开始计时。
pub(super) const SETTLEMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
```

在 `LoopContext` 的 `payload` 字段之后增加字段：

```rust
    /// 中止后结算写入的截止时刻；第一次结算写入时确定，之后的写入共用它。
    settle_deadline: Option<std::time::Instant>,
```

在 `new` 的 `Self { ... }` 里补 `settle_deadline: None,`。在 `stop` 方法之后增加：

```rust
    /// 返回结算写入剩余的时间；运行没有被取消时返回 `None`，写入不受时限约束。
    ///
    /// 时限从第一次结算写入开始计时，之后的写入共用同一个截止时刻；超过之后返回零。
    pub(super) fn settle_budget(&mut self) -> Option<std::time::Duration> {
        if !self.is_cancelled() {
            return None;
        }
        let deadline = *self
            .settle_deadline
            .get_or_insert_with(|| std::time::Instant::now() + SETTLEMENT_TIMEOUT);
        Some(deadline.saturating_duration_since(std::time::Instant::now()))
    }
```

- [ ] **Step 5: 运行单元测试。** 同 Step 3 的命令。预期：3 个测试通过。

- [ ] **Step 6: 写两个失败的集成测试。** 在 `loop_tool_batch.rs` 末尾追加：

```rust
/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回一个独占调用；它开始执行后让会话的每次写入都等待 10 秒，再中止运行。
/// 2. 确认补写的工具结果和终止说明都在 3 秒的结算时限处放弃，各记一条错误，运行仍然以被中断结束。
#[tokio::test]
async fn sdv_settlement_writes_that_exceed_the_time_limit_are_reported() {
    let seen = SeenResults::default();
    let (_host, engine, fake, sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "solo")], seen),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 1).await;
    // 此后的每次写入都要等 10 秒，超过结算写入的 3 秒时限。
    sessions.delay_appends(std::time::Duration::from_secs(10));
    handle.abort();
    let started = std::time::Instant::now();
    let report = tokio::time::timeout(WAIT, running.report())
        .await
        .expect("the loop did not give up on the settlement writes")
        .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "the settlement writes are bounded by one time limit: {:?}",
        started.elapsed()
    );

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(report.errors.len(), 2, "one error per settlement write that was given up");
    assert_eq!(report.errors[0].phase, ErrorPhase::ToolExecution);
    assert_eq!(report.errors[0].reason, LoopErrorReason::HandlerFailed);
    assert!(report.errors[0].message.contains("tool result a was not written"));
    assert!(report.errors[0].message.contains("time limit"));
    assert_eq!(report.errors[1].phase, ErrorPhase::Finalize);
    assert_eq!(report.errors[1].reason, LoopErrorReason::HandlerFailed);
    assert!(report.errors[1].message.contains("interruption notice"));
    assert!(report.errors[1].message.contains("time limit"));
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline,
        ["User:text", "Assistant:use:a"],
        "neither the tool result nor the notice was written"
    );
}
```

在 `loop_session_append.rs` 末尾追加：

```rust
/// 终止说明的写入超过结算时限：记一条结算阶段的错误，运行仍然以被中断结束。
#[tokio::test]
async fn an_interruption_notice_that_exceeds_the_time_limit_is_reported() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (plugin_ctx, sessions) = loop_with_sessions(waiting_model(started.clone())).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running: Arc<dyn LoopHandle> = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    sessions.delay_appends(std::time::Duration::from_secs(10));
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(8), task)
        .await
        .expect("the loop did not give up on the interruption notice")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].phase, ErrorPhase::Finalize);
    assert_eq!(report.errors[0].reason, LoopErrorReason::HandlerFailed);
    assert!(report.errors[0].message.contains("interruption notice"));
    assert!(report.errors[0].message.contains("time limit"));
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(outline, ["User:text"], "only the user input was written");
}
```

- [ ] **Step 7: 运行两个集成测试，确认它们因为等待写入而超时失败。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_batch sdv_settlement_writes
cargo test -p codeagent-plugin-agent-runtime --test loop_session_append an_interruption_notice_that_exceeds
```

预期：都失败在 `the loop did not give up` 这条 `expect` 上：当前写入没有时限，一直等到 10 秒的延迟结束，超过了测试的等待上限。

- [ ] **Step 8: 让结算写入带时限。** 在 `session_append_invoke.rs`：

1. 在 `session_service` 函数之前增加常量和带时限的写入：

```rust
/// 结算写入超过时限时的错误说明；调用方在前面加上是哪一条写入没有写成。
const SETTLEMENT_TIMEOUT_ERROR: &str = "the settlement writes exceeded their time limit of 3s";

/// 把一条消息写入会话；运行被取消后只允许用到结算时限的剩余时间。
///
/// 没有被取消的运行不受时限约束。被取消后，超过剩余时间的写入按失败返回：
/// 这条写入不会完成，调用方按写入失败处理。
async fn append_settling(
    ctx: &mut LoopContext,
    sessions: &ServiceRef<SessionService>,
    message: Message,
) -> Result<(), String> {
    let Some(left) = ctx.settle_budget() else {
        return append_message(sessions, &ctx.input.session_id, message).await;
    };
    match tokio::time::timeout(left, append_message(sessions, &ctx.input.session_id, message)).await
    {
        Ok(result) => result,
        Err(_) => Err(SETTLEMENT_TIMEOUT_ERROR.to_owned()),
    }
}
```

2. 把 `append_tool_results` 的签名和函数体改成下面这样（第一个参数改为上下文，从中取会话 ID；每次写入都重新读取剩余时间）：

```rust
/// 把本轮的工具结果按调用顺序逐条写入会话，一个结果一条消息。
///
/// 没有会话服务时什么也不做。运行被取消后，写入受结算时限约束（见 [`append_settling`]）；
/// 时限用完时后面的结果不再写入。写入失败立即返回，已经写入的结果不回滚；
/// 返回的错误说明里带上出错的工具调用 ID。
pub(super) async fn append_tool_results(
    ctx: &mut LoopContext,
    sessions: Option<&ServiceRef<SessionService>>,
    calls: &[ContentBlock],
    results: &[ToolResult],
) -> Result<(), String> {
    let Some(sessions) = sessions else {
        return Ok(());
    };
    for (call, result) in calls.iter().zip(results) {
        let ContentBlock::ToolUse { id, .. } = call else {
            unreachable!("tool calls only contain ToolUse blocks");
        };
        append_settling(ctx, sessions, tool_result_message(id, result))
            .await
            .map_err(|error| format!("tool result {id} was not written: {error}"))?;
    }
    Ok(())
}
```

3. 把 `append_interruption_notice` 里的写入改成带时限的写入：把

```rust
        if let Err(error) = append_message(&sessions, &ctx.input.session_id, interruption_message()).await {
```

改成

```rust
        if let Err(error) = append_settling(ctx, &sessions, interruption_message()).await {
```

4. 在 `tool_execution_invoke.rs` 的 `tool_execution` 里，把 `let sessions = session_service(plugin_ctx)?;` 之后到函数末尾的 `append_tool_results(...)` 调用改成：

```rust
        let sessions = session_service(plugin_ctx)?;
        let calls = ctx.current_turn.tool_calls.clone();
        let results = ctx.payload.turn.tool_results.clone();
        append_tool_results(ctx, sessions.as_ref(), &calls, &results)
            .await
            .map_err(|error| (LoopErrorReason::HandlerFailed, error))
```

5. 在 `session_messages.rs` 里，把 `use agent_runtime_contracts::execution_and_scheduling::ToolResult;` 改为：

```rust
use agent_runtime_contracts::execution_and_scheduling::{LoopInput, LoopLimits, Prompt, ToolResult};
```

把测试 `tool_results_are_not_written_without_a_session_service` 改为：

```rust
#[tokio::test]
async fn tool_results_are_not_written_without_a_session_service() {
    let calls = [tool_use("call_1")];
    let results = [ToolResult::Completed("first".into())];
    let mut ctx = LoopContext::for_test(
        LoopInput {
            runtime_id: "runtime".into(),
            session_id: "session".into(),
            agent_instance_id: "instance".into(),
            submission_id: "submission".into(),
            run_id: "run".into(),
            prompt: Prompt::text("test"),
            agent_context: Default::default(),
            cancellation: Default::default(),
        },
        LoopLimits::default(),
    );

    append_tool_results(&mut ctx, None, &calls, &results)
        .await
        .expect("没有会话服务时不写入，也不算失败");
}
```

- [ ] **Step 9: 运行测试。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib
cargo test -p codeagent-plugin-agent-runtime --test loop_tool_batch
cargo test -p codeagent-plugin-agent-runtime --test loop_session_append
```

预期：全部通过。`sdv_settlement_writes_that_exceed_the_time_limit_are_reported` 耗时约 3 秒（只有工具结果的写入等满了时限；终止说明拿到的时间已经是零，立即放弃）。Task 4 的两个测试不设置延迟，写入立即完成，不受影响。

- [ ] **Step 10: 同步设计文档。** 在 `agent-loop-design.md` 的 6.4 里，找到以“取消只有一个来源：外部调用 `abort()`”开头的那一段，在它之后增加一段：

```markdown
**中止后的结算写入时限。** 运行被取消后，循环为中止补写的工具结果和终止说明共用一个 3 秒的总时限，从第一次结算写入开始计时；这些写入不使用本次运行的取消令牌。超时后，已经写入的不回滚，剩下的不再写，每次没有写成的写入都在运行报告里记一条错误：工具结果记在工具执行阶段，终止说明记在结算阶段，原因都是 `HandlerFailed`，说明里带上调用 ID 或“终止说明”以及超过了时限。循环继续结束并回到 idle。正常运行时的写入不受这个时限约束。代价是超时后会话里可能缺少工具结果，下一轮的模型请求可能被模型服务拒绝；运行报告会反映这种情况。
```

- [ ] **Step 11: 提交。**

```powershell
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/context.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/support/session_recorder.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/session_messages.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/context.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_session_append.rs docs/execution-and-scheduling/agent-loop-design.md
git commit -m "feat(agent-runtime): bound the settlement writes after an abort to three seconds"
```

---

## Task 6: 句柄状态变化时发出事件

**Files:**
- 修改：`P/src/v2/loop_runtime/handle.rs`
- 修改：`P/src/v2/loop_runtime/mod.rs`
- 修改：`P/tests/unit/v2/loop_runtime/handle.rs`
- 修改：`P/tests/loop.rs`
- 修改：`docs/execution-and-scheduling/agent-loop-design.md`（状态机一节）

**Interfaces:**
- 消费：Task 1 的 `LoopStatusEvent`、`LoopStatusNotification`（经 `mod.rs` 重新导出）。
- 产出：`LoopEngine`/`DefaultLoopHandle` 在状态变化后发出 `LoopStatusEvent`，通知里是 `session_id`、`run_id`、`previous`、`current`。运行时层和客户端不需要修改。

设计文档 4.7：Idle → Running 在 `run` 受理后发出；Running → Interrupting 在中止被接受、中断已登记、令牌已取消之后发出；回到 Idle 的事件在 `LoopEnd` 阶段事件之后发出，是本次运行的最后一个循环事件。事件在状态锁释放之后发出；没有宿主运行上下文时不发。状态不变时不发。

- [ ] **Step 1: 写失败的集成测试。** 在 `loop.rs` 的 `observe_stages` 之后增加一个同时记录阶段事件和状态事件的辅助：

```rust
/// 按发出顺序记录阶段事件和状态事件，每种事件一行简写，用来核对它们的先后。
fn observe_loop_events(ctx: &PluginRunContext) -> Arc<Mutex<Vec<String>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let stages = Arc::clone(&events);
    ctx.on::<LoopStageEvent>(Listener::sync(
        move |_, notice: LoopStageNotification| {
            stages.lock().unwrap().push(format!("stage:{:?}", notice.stage));
            Ok(())
        },
    ))
    .unwrap();
    let statuses = Arc::clone(&events);
    ctx.on::<LoopStatusEvent>(Listener::sync(
        move |_, notice: LoopStatusNotification| {
            statuses
                .lock()
                .unwrap()
                .push(format!("status:{:?}->{:?}", notice.previous, notice.current));
            Ok(())
        },
    ))
    .unwrap();
    events
}

/// 只取状态事件，按发出顺序。
fn status_events(events: &[String]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event.starts_with("status:"))
        .cloned()
        .collect()
}
```

在文件末尾追加两个测试：

```rust
/// 正常运行发出 Idle → Running 和 Running → Idle；后者在 LoopEnd 之后，是最后一个循环事件。
#[tokio::test]
async fn a_completed_run_announces_running_and_idle_around_its_stages() {
    let (_runtime, plugin_ctx) = model_context(final_answer_model()).await;
    let events = observe_loop_events(&plugin_ctx);

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let events = events.lock().unwrap().clone();
    assert_eq!(
        status_events(&events),
        ["status:Idle->Running", "status:Running->Idle"]
    );
    assert_eq!(events.first().map(String::as_str), Some("status:Idle->Running"));
    assert!(
        events[events.len() - 2].starts_with("stage:LoopEnd"),
        "LoopEnd is the last stage event: {events:?}"
    );
    assert_eq!(events.last().map(String::as_str), Some("status:Running->Idle"));
}

/// 中止后发出 Running → Interrupting；重复中止不重复发事件；Interrupting → Idle 是最后一个事件。
#[tokio::test]
async fn an_aborted_run_announces_interrupting_once_and_then_idle() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (_runtime, plugin_ctx) = model_context(waiting_model(started.clone())).await;
    let events = observe_loop_events(&plugin_ctx);
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running = handle.clone();
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    // 状态已经是 Interrupting，重复的中止不改变状态，也不发事件。
    assert_eq!(handle.abort(), AbortResult::AlreadyStopping);
    let report = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    // 运行已结束，再次中止也不发事件。
    assert_eq!(handle.abort(), AbortResult::AlreadyCompleted);

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    let events = events.lock().unwrap().clone();
    assert_eq!(
        status_events(&events),
        [
            "status:Idle->Running",
            "status:Running->Interrupting",
            "status:Interrupting->Idle",
        ]
    );
    assert!(
        events[events.len() - 2].starts_with("stage:LoopEnd"),
        "LoopEnd is the last stage event: {events:?}"
    );
    assert_eq!(
        events.last().map(String::as_str),
        Some("status:Interrupting->Idle")
    );
}
```

- [ ] **Step 2: 运行测试，确认失败原因是事件类型没有导出。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop announces
```

预期：编译失败，错误为 `cannot find type LoopStatusNotification / LoopStatusEvent in this scope`。（如果 Task 1 还没有完成，这个错误会一直存在：先完成 Task 1。）

- [ ] **Step 3: 导出新事件类型。** 在 `mod.rs` 的 `pub use agent_runtime_contracts::services::execution_and_scheduling::{ ... }` 列表里，把

```rust
    LoopStage, LoopStageEvent, LoopStageNotification,
```

改成

```rust
    LoopStage, LoopStageEvent, LoopStageNotification, LoopStatusEvent, LoopStatusNotification,
```

- [ ] **Step 4: 实现状态事件。** 在 `handle.rs` 里：

1. 把 `use super::{ ... }` 改为同时导入两个新类型：

```rust
use super::{
    LoopContext, LoopEngine, LoopLifecycleStage, LoopStage, LoopStatusEvent,
    LoopStatusNotification, StopState, llm_request_invoke::{call_context, configured_model},
};
```

2. 在 `impl DefaultLoopHandle`（第一个 impl 块，`plugin_ctx` 方法所在的块）末尾增加：

```rust
    /// 状态变化后发出状态事件。状态没有变化，或者没有宿主运行上下文时什么也不做。
    ///
    /// 调用前必须已经释放状态锁：监听器在 `emit` 里同步执行，它们可能查询句柄状态。
    fn emit_status(&self, input: &LoopInput, previous: LoopStatus, current: LoopStatus) {
        if previous == current {
            return;
        }
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let _ = plugin_ctx.emit::<LoopStatusEvent>(LoopStatusNotification {
            session_id: input.session_id.clone(),
            run_id: input.run_id.clone(),
            previous,
            current,
        });
    }
```

3. 在 `run()` 里，把 `control.status = LoopStatus::Running;` 和它所在的代码块 `}` 之后、`let mut ctx = LoopContext::new(` 之前，插入一行：

```rust
        self.emit_status(&self.input, LoopStatus::Idle, LoopStatus::Running);
```

4. 把 `abort()` 的整个函数体替换为（锁在代码块结束时释放，事件在锁外发出）：

```rust
    fn abort(&self) -> AbortResult {
        let accepted = {
            let mut c = self.control.lock().unwrap();
            match c.status {
                LoopStatus::Interrupting => AbortResult::AlreadyStopping,
                LoopStatus::Idle if !c.sealed => AbortResult::Rejected,
                LoopStatus::Running if !c.sealed => {
                    c.status = LoopStatus::Interrupting;
                    // 中断是停止状态的一个来源，与其他停止原因一样登记在 StopState 里；
                    // 取消令牌同时通知正在等待的模型请求和工具调用。
                    self.stop.lock().unwrap().interrupt();
                    self.input.cancellation.cancel();
                    AbortResult::Accepted
                }
                _ => AbortResult::AlreadyCompleted,
            }
        };
        // 被拒绝、重复的中止和运行结束后的中止都没有改变状态，不发事件。
        if accepted == AbortResult::Accepted {
            self.emit_status(
                &self.input,
                LoopStatus::Running,
                LoopStatus::Interrupting,
            );
        }
        accepted
    }
```

5. 把 `execute()` 改为在 `LoopEnd` 之后发出回到 Idle 的事件：

```rust
    async fn execute(&self, ctx: &mut LoopContext) {
        self.engine.run_turns(ctx, self).await;
        self.engine
            .lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopEnd)
            .await;
        let previous = self.finish_report(ctx);
        self.engine.emit_stage(
            ctx,
            LoopStage::LoopEnd {
                outcome: ctx.report.outcome.clone(),
                stop_reason: ctx.report.stop_reason.clone(),
                turn_count: ctx.report.turns.len(),
            },
        );
        // 回到 idle 的事件是本次运行的最后一个循环事件，所以排在 LoopEnd 之后。
        self.emit_status(&ctx.input, previous, LoopStatus::Idle);
    }
```

6. 把 `finish_report` 改为返回变更前的状态：签名改为

```rust
    fn finish_report(&self, ctx: &mut LoopContext) -> LoopStatus {
```

在 `control.sealed = true;` 之后加上 `let previous = control.status;`，在函数末尾 `control.status = LoopStatus::Idle;` 之后加上 `previous`。并把文档注释补一句“返回变更前的状态，供调用方发出状态事件”：

```rust
    /// 结算运行报告：运行结果和停止原因都取自停止状态，然后封口句柄。
    /// 返回变更前的状态，供调用方发出回到 idle 的状态事件。
```

- [ ] **Step 5: 运行测试。**

```powershell
cargo test -p codeagent-plugin-agent-runtime --test loop
cargo test -p codeagent-plugin-agent-runtime --lib
```

预期：全部通过，包括两个新测试。

- [ ] **Step 6: 在句柄的单测里补一条状态断言。** `P/tests/unit/v2/loop_runtime/handle.rs` 的 `settled_turn_is_cleared_before_run_returns` 把状态预置为 Running 后直接调用 `execute`，覆盖了“没有宿主上下文时 `execute` 不发事件也不出错”。在 `handle.execute(&mut ctx).await;` 之后、`assert_eq!(ctx.report.outcome, outcome);` 之前加一行：

```rust
        assert_eq!(handle.control.lock().unwrap().status, LoopStatus::Idle);
```

运行：

```powershell
cargo test -p codeagent-plugin-agent-runtime --lib settled_turn_is_cleared
```

预期：通过。

- [ ] **Step 7: 同步设计文档。** 在 `agent-loop-design.md` 的状态机一节，找到以“Idle 表示没有活动 Loop”开头的那一段，在它之后增加一段：

```markdown
句柄状态每次变化都发出一个 `LoopStatusEvent`（事件名 `agent-runtime/loop-status`），通知里带会话 ID、运行 ID、变更前后的状态。Idle → Running 在 `run` 受理后发出；Running → Interrupting 在中止被接受、中断已登记并且令牌已取消之后发出；回到 Idle 的事件在 `LoopEnd` 阶段事件之后发出，是本次运行的最后一个循环事件。中止被拒绝、重复中止和运行已结束这三种情况状态不变，不发事件。事件在状态锁释放之后发出；没有宿主运行上下文时不发，与阶段事件一致。`LoopStageEvent` 不变。
```

- [ ] **Step 8: 提交。**

```powershell
git add crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/handle.rs crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/mod.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/handle.rs crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop.rs docs/execution-and-scheduling/agent-loop-design.md
git commit -m "feat(agent-runtime): emit a loop status event whenever the handle status changes"
```

---

## Task 7: shell 收到结束信号后立即强制结束进程树

**Files:**
- 修改：`crates/core/plugins/tools-and-extensions/tool-shell/src/shell.rs`（`ShellExecutorConfig::validate`）
- 修改：`crates/core/plugins/tools-and-extensions/tool-shell/tests/shell_cancellation.rs`
- 修改：`crates/core/bootstrap/src/service/runtime_plugins/tools.rs:115`
- 修改：`docs/execution-and-scheduling/agent-loop-design.md`（如该文档提到了 shell 的宽限期；没有提到就不改）

**Interfaces:**
- 配置取值：`ShellExecutorConfig::termination_grace` 允许 `Duration::ZERO`，含义是收到结束信号后不等待，直接强制结束进程树。执行器（`local-subprocess-executor`）的代码不改，它已经接受 0：`executor.rs` 只检查 `checked_add` 是否溢出，`process_tree.rs::terminate` 在 `elapsed() >= grace` 时立即强制结束。

设计文档 4.6。写计划时核对代码发现一处设计没有覆盖到的地方：`ShellExecutorConfig::validate` 目前要求宽限期为正数（`shell.rs:38` 的 `self.termination_grace.is_zero()` 会让挂载插件时返回 `InvalidRequest`）。所以只把 `bootstrap` 的配置改成 0 会让 shell 工具挂载失败，本任务必须同时放宽这条校验。这是 `tool-shell` 的配置校验，不是执行器代码。

- [ ] **Step 1: 写失败的集成测试。** 在 `tool-shell/tests/shell_cancellation.rs` 末尾追加：

```rust
/// A zero termination grace is a valid configuration: cancellation ends the
/// process tree at once instead of waiting for a graceful exit.
#[tokio::test]
async fn zero_termination_grace_is_accepted_and_ends_the_process_tree_at_once() {
    for (kind, _) in shell_environment::programs() {
        let f = Fixture::configured(
            kind,
            |_, shell| shell.shell.termination_grace = Duration::ZERO,
            Some(PreToolDecision::Allow),
        )
        .await;
        let token = CancellationToken::new();
        let context = call_context_with_token(&f, token.clone());
        let name = tool_name(kind);
        let started = std::time::Instant::now();
        let service = f.service.clone();
        let prepare = service
            .prepare(
                call(name, serde_json::json!({ "command": waiting_script(kind) })),
                context,
            )
            .await
            .unwrap();
        let prepared = match prepare {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => panic!("unexpected finish: {result:?}"),
        };
        let execution = tokio::spawn(async move { service.invoke(prepared).await.unwrap() });
        wait_for_start(&f).await;
        token.cancel();
        let invocation = tokio::time::timeout(Duration::from_secs(15), execution)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(invocation.outcome(), Err(ToolRuntimeError::Cancelled)),
            "{kind:?}: {:?}",
            invocation.outcome()
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{kind:?}: a zero grace must not wait before forcing the process tree to end: {:?}",
            started.elapsed()
        );
        assert_eq!(f.native.snapshot().occupied, 0);
        close(f).await;
    }
}
```

- [ ] **Step 2: 运行测试，确认失败原因是配置被拒绝。**

```powershell
cargo test -p codeagent-plugin-tool-shell --test shell_cancellation zero_termination_grace
```

预期：失败，错误信息里是 `called ``Result::unwrap()`` on an ``Err`` value` 和 `InvalidRequest`，说明 `termination grace positive` 这条校验拒绝了 0。

- [ ] **Step 3: 放宽配置校验。** 把 `shell.rs` 里 `ShellExecutorConfig` 的文档注释和 `validate` 改为：

```rust
    /// Native termination grace; zero ends the process tree as soon as cancellation
    /// arrives. a shell timeout does not skip resource cleanup.
    pub termination_grace: Duration,
```

```rust
    pub(crate) fn validate(&self) -> Result<(), ShellError> {
        if Instant::now().checked_add(self.termination_grace).is_none()
            || [&self.bash, &self.powershell]
                .into_iter()
                .flatten()
                .any(|program| program.is_empty())
        {
            return Err(ShellError::InvalidRequest {
                detail: "interpreter names must be nonempty and termination grace representable".into(),
            });
        }
        Ok(())
    }
```

- [ ] **Step 4: 运行测试。** 同 Step 2 的命令。预期：通过，耗时在 1 秒量级（启动 shell 加上强制结束）。

- [ ] **Step 5: 把宿主装配的宽限期改为 0。** 在 `crates/core/bootstrap/src/service/runtime_plugins/tools.rs` 里把：

```rust
                    termination_grace: Duration::from_secs(5),
```

改成：

```rust
                    // 收到结束信号后立即强制结束进程树，不等工具自己退出。
                    termination_grace: Duration::ZERO,
```

- [ ] **Step 6: 回归执行器和 shell 的现有测试。**

```powershell
cargo test -p codeagent-plugin-tool-shell
cargo test -p codeagent-plugin-local-subprocess-executor
cargo test -p codeagent-bootstrap
```

预期：全部通过。执行器和 shell 的现有测试用自己的宽限期（50ms、100ms、800ms），不依赖 `bootstrap` 的默认值。超时路径现在在 `bootstrap` 装配下也是立即强制结束，这是设计文档 4.6 写明的取舍。

- [ ] **Step 7: 提交。**

```powershell
git add crates/core/plugins/tools-and-extensions/tool-shell/src/shell.rs crates/core/plugins/tools-and-extensions/tool-shell/tests/shell_cancellation.rs crates/core/bootstrap/src/service/runtime_plugins/tools.rs
git commit -m "feat(tool-shell): end the process tree at once when asked to stop"
```

---

## Task 8: e2e 复跑并把中止时限收紧到 1 秒

**Files:**
- 修改：`e2e/run_e2e.py`（`ABORT_LATENCY_LIMIT`、`_check_abort`）
- 修改：`e2e/README.md`

`e2e/` 通过 `.git/info/exclude` 忽略，本任务不产生提交。`e2e/runs/` 下已有的记录是实现前的数据，设计文档 1.1 的表格引用了它们；本次复跑的记录另存，不要覆盖。

**关于设计文档 6.2 的用例 13（并行执行多个 Bash 时中止）。** 这条用例在当前的工具集下构造不出来，本任务不新增它：`Bash` 是独占调用（`e2e/README.md` 用例 03、05 已经验证：一轮里的多个 `Bash` 逐个执行），而 README 用例 04 的说明写明当前没有可以并行、单次又足够慢的工具。“整批在途调用一起丢弃”由 `P/tests/loop_tool_batch.rs` 里的集成测试覆盖：Task 2 的 `sdv_abort_does_not_wait_for_a_running_call`（一个在途调用）和原有的 `sdv_abort_during_a_parallel_batch_answers_every_call`（一批在途调用）。执行时把这一点写进 README 的「还没有验证的场景」，设计文档 6.2 的表格已同步注明。

- [ ] **Step 1: 收紧中止时限。** 在 `run_e2e.py` 里把：

```python
# 中止请求发出后，运行必须在这个时间内报告结束；超过它说明中止没有打断正在进行的工作。
# 上限留出 shell 工具的温和终止等待（宿主配置为 5 秒）：不响应温和终止的命令要等满这段时间才被强杀。
ABORT_LATENCY_LIMIT = 8.0
```

改成：

```python
# 中止请求发出后，运行必须在这个时间内报告结束；超过它说明中止没有打断正在进行的工作。
# 循环不再等待工具调用，shell 收到结束信号后立即强制结束进程树，所以上限是 1 秒。
ABORT_LATENCY_LIMIT = 1.0
```

- [ ] **Step 2: 给共用判定加上“会话末尾是终止说明”。** 在 `run_e2e.py` 的 `_check_abort` 之前增加两个辅助函数：

```python
def _roles(payload):
    """Every string stored under a `role` key anywhere in a JSON payload."""
    found = []
    if isinstance(payload, dict):
        for key, value in payload.items():
            if key == "role" and isinstance(value, str):
                found.append(value)
            else:
                found.extend(_roles(value))
    elif isinstance(payload, list):
        for item in payload:
            found.extend(_roles(item))
    return found


def _interruption_notice_is_last(run):
    """(True, why) when the interruption notice is the last message of the aborted run.

    The loop writes the notice after every cancelled tool result, so the client must
    receive its text and it must be the last message created before the run ended.
    """
    created = []
    delivered = False
    for at, name, payload in run.events:
        if run.aborted_at is not None and at < run.aborted_at:
            continue
        if name == "message.created":
            created.append(_roles(payload))
        if "[Request interrupted by user]" in json.dumps(payload, ensure_ascii=False):
            delivered = True
    if not delivered:
        return False, "the interruption notice did not reach the client"
    if not created:
        return False, "no message was created after the abort"
    if "user" not in created[-1]:
        return False, "the last message after the abort is not the interruption notice (roles %s)" % created[-1]
    return True, "the interruption notice is the last message of the run"
```

在 `_check_abort` 里，把 `if not run.went_idle():` 那一段之后、`ABORT SLOW` 判定之前插入：

```python
    ok, why = _interruption_notice_is_last(run)
    if not ok:
        return False, why
```

- [ ] **Step 3: 启动服务并先跑一个用例确认判定写得对。** 在另一个终端里启动服务，保持它运行：

```powershell
cargo dev serve --port 8765 --token 1
```

在本终端运行：

```powershell
python -I e2e/run_e2e.py --case "12"
```

预期：通过，摘要里有 `the interruption notice is the last message of the run`，中止到结束的间隔在 0.1 秒以内。如果判定报告 `the interruption notice did not reach the client`，先确认是判定的问题还是行为的问题：用 `call("GET", "/api/v2/session/%s/message" % run.session)` 查看这个会话的消息（在 `main` 里临时打印最后三条），会话里有终止说明而事件流里没有，说明事件流不携带合成消息的正文，这时改为用这个接口的响应做判定（取消息列表的最后一条，核对角色和正文），并在最终说明里写明这一点；会话里也没有终止说明，说明 Task 4 的行为没有生效，回到 Task 4 排查。

- [ ] **Step 4: 复跑全部中止类用例。**

```powershell
python -I e2e/run_e2e.py --case "06,07,09,10,11,12"
```

预期：6 个用例全部 `PASS`，每个用例的中止到结束间隔不超过 1 秒，没有 `ABORT SLOW`。用例 07 里每个调用的结果文字现在是 `The tool call was cancelled by the user before it completed. ...`，判定里的 `"cancelled" in content` 仍然成立。用例 11 的第二次运行照常完成。

如果工具执行中中止的用例（06、07、10、11）仍然需要 5 秒以上：确认服务是用本次改动的代码重新构建的；然后在 `e2e/runs/` 的记录里看 `message.part.updated` 的事件时间，判断是循环在等工具（工具结果的时间晚于中止 1 秒）还是进程结束得晚（运行已结束、但稍后还有进程相关的记录），分别回到 Task 2 和 Task 7。

- [ ] **Step 5: 记录 idle 之后进程树的结束时间。** 用例 06 的命令是 `powershell Start-Sleep -Seconds 20`，中止 20 秒后它不该还在运行。用例结束后在 PowerShell 里执行：

```powershell
Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" | Where-Object { $_.CommandLine -like '*LONG_RAN_67890*' } | Measure-Object | ForEach-Object { "leftover processes: $($_.Count)" }
```

预期：`leftover processes: 0`。把结果写进最终说明（设计文档 6.2 要求记录实际耗时；进程树的结束时刻脚本没有测量，这里用“运行结束后没有残留进程”代替，并在 README 的「还没有验证的场景」里写明进程树结束时刻没有单独测量）。

- [ ] **Step 6: 更新 README。** 在 `e2e/README.md` 里做下面几处修改：

1. 「中止类用例的判定」第 3 条：

```markdown
3. 从发出中止请求到收到 `session.completed` 不超过 1 秒。超过它说明中止没有打断正在进行的工作。
```

2. 第 4 条之后增加一条，并把后面的条目顺延：

```markdown
5. 运行结束后，会话里最后一条消息是终止说明：客户端收到了 `[Request interrupted by user]`，并且它排在所有被取消的工具结果之后。
```

3. 把以“间隔超过 1 秒时脚本额外打印一行 `ABORT SLOW`”开头的整段替换为：

```markdown
间隔超过 1 秒时脚本额外打印一行 `ABORT SLOW`。循环在运行被中止后不再等待工具调用，直接补写工具结果并结束运行；shell 工具收到结束信号后立即强制结束进程树，宿主配置的宽限期（`crates/core/bootstrap/src/service/runtime_plugins/tools.rs` 里的 `termination_grace`）是 0。所以工具执行中中止和模型生成中中止的间隔都在 0.1 秒以内。回到 idle 和进程实际结束是两个时刻：旧进程的退出确认由执行器负责，不占用循环。
```

4. 「还没有验证的场景」增加两条：

```markdown
- 并行执行多个进程时中止（设计里的 e2e 用例 13）。`Bash` 是独占调用，当前没有可以并行、单次又足够慢的工具，所以构造不出来；整批在途调用一起丢弃由 `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs` 里的集成测试覆盖。
- 进程树实际结束的时刻。脚本只确认运行结束后没有残留进程，没有单独测量从进程收到结束信号到退出的耗时。
```

5. 「用例」一节的说明里，`prompts/abort/ 中止类用例（06、07、09、10、11、12）的提示词` 保持不变（没有新增 13）。

---

## Task 9: 全量验证与收尾

**Files:**
- 修改：`docs/superpowers/specs/2026-12-07-agent-loop-abort-design.md`（如果实现过程中有与设计不一致的地方，在对应小节注明）

- [ ] **Step 1: 全量检查。** 在仓库根目录依次运行：

```powershell
cargo check --workspace --all-targets --locked
python -B scripts/check_test_layout.py
cargo test -p codeagent-plugin-agent-runtime
cargo test -p codeagent-plugin-tool-shell
cargo test -p codeagent-plugin-local-subprocess-executor
```

预期：全部通过，没有新增告警。`check_test_layout.py` 必须通过：本计划新增的单元测试文件 `P/tests/unit/v2/loop_runtime/context.rs` 通过 `context.rs` 末尾的 `#[cfg(test)] #[path]` 入口引入，`src/` 下没有新增测试文件。

- [ ] **Step 2: 核对设计文档的每一条都有对应的实现和测试。** 逐项确认：

| 设计文档 | 实现 | 测试 |
|---|---|---|
| 4.2 停止等待工具 | Task 2 | `tool_execution_invoke.rs` 单测 1–5、`sdv_abort_does_not_wait_for_a_running_call` |
| 4.3 每个调用都有结果 | Task 2 | 原有中止类集成测试 |
| 4.4 已取消结果的文字 | Task 3 | `results_without_text_use_a_fixed_description` |
| 4.4 终止说明 | Task 4 | `interruption_notice_is_a_synthesized_user_message_marked_for_clients`、`sdv_an_aborted_run_writes_tool_results_then_the_interruption_notice`、`an_abort_during_model_generation_writes_only_the_interruption_notice` |
| 4.5 结算写入时限 | Task 5 | `context.rs` 单测 3 个、两个超时集成测试 |
| 4.6 进程结束 | Task 7 | `zero_termination_grace_is_accepted_and_ends_the_process_tree_at_once` |
| 4.7 状态事件 | Task 1、6 | `loop.rs` 的两个状态事件测试、契约仓测试 |
| 6.1 句柄 9 | 现有行为 | `abort_finalizes_the_turn_and_seals_the_handle` |
| 6.2 e2e | Task 8 | 用例 06、07、09、10、11、12 |

发现遗漏时，先补测试再补实现，不要跳过。

- [ ] **Step 3: 持久化内容清理审查。** 按仓库的 `AGENTS.md` 逐项检查，只清理确认没有用途的内容：

1. `e2e/runs/`：实现前的旧记录只在设计文档 1.1 的表格里被引用为耗时数据，数字已经写进文档，记录本身不再需要；确认本次复跑的新记录（06、07、09、10、11、12）完整后，删除旧记录，保留新记录。
2. `e2e/scratch/`：本次复跑没有用 04、05 的占位符，脚本不会创建文件；如果目录里有 `_check_*.mjs`、`*.html`、`*.js`、`*.css`，它们不属于本任务，用途不明，保留不动并在最终说明里列出。
3. `tmp/`、`target/`：构建产物和运行证据，按仓库约定保留在忽略目录里，不手工删除。
4. 计划执行过程中产生的临时打印（Task 8 Step 3 里临时加的调试输出）在提交或结束前删除。

- [ ] **Step 4: 在最终说明里报告。** 包括：每个任务的提交号；`cargo test` 和 e2e 的实际结果；e2e 各用例的中止到 idle 的耗时，与设计文档 1.1 表格的对比；Step 3 的清理审查结果（删除了什么、保留了什么及原因）；与设计不一致的地方（目前已知两处：`tool-shell` 的配置校验需要放宽才能使用 0 宽限期；e2e 用例 13 无法构造，由集成测试覆盖）。