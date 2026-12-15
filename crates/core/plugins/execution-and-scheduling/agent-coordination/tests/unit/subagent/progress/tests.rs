//! `SubagentProgress` 的行为：只在被跟踪的子会话上、只在调用了工具的轮次上报。
//!
//! 进度上报表只依赖任务运行时端口这一个上游，因此这些用例经 `src/subagent/progress.rs` 的
//! `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标，用一个只记录 `progress` 的替身断言端口入参。
//! 事件监听器的装配由插件集成用例（`tests/plugin.rs`）覆盖：那里有真实的 Cordis 上下文。
//!
//! 边界集中在三处：没有工具的轮次不报、未跟踪的会话不报、收场之后不再报。轮次计数（`round`）
//! 与"本轮的最近工具"一起被钉住——登记簿不解释轮次，但端口契约把它写成"每完成一轮加一"。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use agent_coordination_contracts::ports::{
    CancelHook, CancelOrigin, TaskError, TaskId, TaskRegistration, TaskRegistrationReceipt,
    TaskStatus, TaskTerminalResult,
};

use super::*;

/// 只记录 `progress` 的任务端口替身；其余入口一律 `unreachable!`。
///
/// 被不可达分支打中即说明进度层越过了端口形状：这种回归应当在第一个用例上炸出来，而不是拿到一个
/// 看似合理的空值。
struct RecordingTasks {
    /// 上报过的入参，按调用顺序。
    reports: Mutex<Vec<(TaskHandle, TaskProgress)>>,
    /// `progress` 被调用的次数，含失败调用。
    attempts: AtomicUsize,
    /// 置位后 `progress` 返回 [`TaskError::Unavailable`]。
    unavailable: AtomicBool,
}

impl RecordingTasks {
    /// 构造一个接受上报、记录入参的替身。
    fn new() -> Self {
        Self {
            reports: Mutex::new(Vec::new()),
            attempts: AtomicUsize::new(0),
            unavailable: AtomicBool::new(false),
        }
    }

    /// 脚本化：之后的 `progress` 都按不可用失败。
    fn script_unavailable(&self) {
        self.unavailable.store(true, Ordering::SeqCst);
    }

    /// 已记录的上报。
    fn reports(&self) -> Vec<(TaskHandle, TaskProgress)> {
        self.reports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// `progress` 的调用次数。
    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

impl TaskRuntimePort for RecordingTasks {
    fn is_available(&self) -> bool {
        true
    }

    fn register(
        &self,
        _registration: TaskRegistration,
        _cancel: Option<CancelHook>,
    ) -> Result<TaskRegistrationReceipt, TaskError> {
        unreachable!("the progress layer never registers a task")
    }

    fn progress(
        &self,
        handle: &TaskHandle,
        progress: TaskProgress,
    ) -> Result<TaskStatus, TaskError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(TaskError::Unavailable);
        }
        self.reports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((handle.clone(), progress));
        Ok(TaskStatus::Running)
    }

    fn finish(
        &self,
        _handle: &TaskHandle,
        _result: TaskTerminalResult,
    ) -> Result<TaskStatus, TaskError> {
        unreachable!("the progress layer never settles a task")
    }

    fn stop(&self, _task_id: &TaskId, _origin: CancelOrigin) -> Result<TaskStatus, TaskError> {
        unreachable!("the progress layer never stops a task")
    }
}

/// 装配一份上报表与一个可断言的替身。
fn rig() -> (SubagentProgress, Arc<RecordingTasks>) {
    let tasks = Arc::new(RecordingTasks::new());
    (SubagentProgress::new(tasks.clone()), tasks)
}

/// 一个固定的任务句柄。
fn handle(task_id: &str) -> TaskHandle {
    TaskHandle {
        task_id: TaskId::new(task_id),
    }
}

/// 一次固定的子会话标识。
fn session(session_id: &str) -> SessionId {
    SessionId::from(session_id)
}

#[test]
fn a_turn_with_a_tool_reports_the_round_and_the_last_tool() {
    let (progress, tasks) = rig();
    progress.track(session("agent-1"), handle("task-1"));
    progress.observe_tool_completed(&session("agent-1"), "Bash");

    progress.complete_turn(&session("agent-1"));

    let reports = tasks.reports();
    assert_eq!(reports.len(), 1, "one turn produces one progress report");
    let (reported_handle, reported) = &reports[0];
    assert_eq!(reported_handle, &handle("task-1"));
    assert_eq!(reported.round, 1, "the first completed turn is round one");
    assert_eq!(
        reported.last_tool.as_deref(),
        Some("Bash"),
        "the tool of this turn is reported"
    );
}

#[test]
fn a_turn_without_tools_only_advances_the_round() {
    let (progress, tasks) = rig();
    progress.track(session("agent-1"), handle("task-1"));

    // 只有文本、没有工具调用的轮次：不上报，但轮次计数照样推进。
    progress.complete_turn(&session("agent-1"));
    assert!(
        tasks.reports().is_empty(),
        "a turn without tool calls has no progress to report"
    );

    progress.observe_tool_completed(&session("agent-1"), "Read");
    progress.complete_turn(&session("agent-1"));
    let reports = tasks.reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].1.round, 2,
        "the round counts every completed turn, not only the reported ones"
    );
    assert_eq!(reports[0].1.last_tool.as_deref(), Some("Read"));
}

#[test]
fn the_last_tool_of_the_turn_wins() {
    let (progress, tasks) = rig();
    progress.track(session("agent-1"), handle("task-1"));
    progress.observe_tool_completed(&session("agent-1"), "Bash");
    progress.observe_tool_completed(&session("agent-1"), "Read");

    progress.complete_turn(&session("agent-1"));

    assert_eq!(tasks.reports()[0].1.last_tool.as_deref(), Some("Read"));
}

#[test]
fn a_reported_tool_is_not_repeated_in_the_next_turn() {
    let (progress, tasks) = rig();
    progress.track(session("agent-1"), handle("task-1"));
    progress.observe_tool_completed(&session("agent-1"), "Bash");
    progress.complete_turn(&session("agent-1"));

    // 下一轮没有工具：上一轮的最近工具不能跟着再报一次。
    progress.complete_turn(&session("agent-1"));

    assert_eq!(
        tasks.reports().len(),
        1,
        "the tool belongs to one turn only"
    );
}

#[test]
fn an_untracked_session_is_ignored() {
    let (progress, tasks) = rig();
    progress.observe_tool_completed(&session("agent-1"), "Bash");
    progress.complete_turn(&session("agent-1"));

    assert_eq!(tasks.attempts(), 0, "nothing is reported for a stranger");
}

#[test]
fn forgetting_a_run_stops_further_reports() {
    let (progress, tasks) = rig();
    progress.track(session("agent-1"), handle("task-1"));
    progress.forget(&session("agent-1"));
    // 重复删除是幂等的：收场路径可能调两次。
    progress.forget(&session("agent-1"));

    progress.observe_tool_completed(&session("agent-1"), "Bash");
    progress.complete_turn(&session("agent-1"));

    assert_eq!(tasks.attempts(), 0, "a forgotten run reports nothing");
}

#[test]
fn re_tracking_starts_a_new_run_at_round_one() {
    let (progress, tasks) = rig();
    progress.track(session("agent-1"), handle("task-1"));
    progress.observe_tool_completed(&session("agent-1"), "Bash");
    progress.complete_turn(&session("agent-1"));

    // 同一个子会话上的新运行（续命/重试）覆盖旧条目：轮次与最近工具都属于上一次运行。
    progress.track(session("agent-1"), handle("task-2"));
    progress.observe_tool_completed(&session("agent-1"), "Read");
    progress.complete_turn(&session("agent-1"));

    let reports = tasks.reports();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1].0, handle("task-2"));
    assert_eq!(reports[1].1.round, 1, "the new run starts counting again");
    assert_eq!(reports[1].1.last_tool.as_deref(), Some("Read"));
}

#[test]
fn a_failed_report_does_not_panic_or_change_the_round() {
    let (progress, tasks) = rig();
    tasks.script_unavailable();
    progress.track(session("agent-1"), handle("task-1"));
    progress.observe_tool_completed(&session("agent-1"), "Bash");

    progress.complete_turn(&session("agent-1"));

    assert_eq!(tasks.attempts(), 1, "the report was attempted once");
    assert!(tasks.reports().is_empty(), "nothing was recorded");
}
