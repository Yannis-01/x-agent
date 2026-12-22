//! 关闭收敛的私有记账：`MemberLedger::cancel_member` 只取消一个成员的轮次，以及档案状态到操作
//! 状态的映射。
//!
//! 这些用例不需要上游服务：台账只有令牌与计数，状态映射是纯函数。端到端行为（关闭请求、终止
//! 顺序、三处收敛的独立性）在 `tests/team_shutdown.rs`。入口见 `src/team/shutdown.rs` 里的
//! `#[cfg(test)] #[path]`。

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;

use super::*;
use crate::team::members::{MemberLedger, MemberRound, SettleFuture};
use subagent_contracts::ports::{
    CancelHook, CancelOrigin, TaskError, TaskHandle, TaskId, TaskProgress, TaskRegistration,
    TaskRegistrationReceipt, TaskRuntimePort, TaskStatus, TaskTerminalResult,
};

/// 恒不可用的任务运行时端口：这些用例不碰任务登记簿，台账的取消分支也不会请求 `stop`。
///
/// 注册表服务变成必需依赖后，生产侧不再有这种形态；单测只需要一个"永远拒绝"的对象，因此
/// 就地定义在测试文件里，不给 `src/` 留测试专用类型。
struct NoTasks;

impl TaskRuntimePort for NoTasks {
    /// 恒为 `false`：本桩只表达"没有登记簿"。
    fn is_available(&self) -> bool {
        false
    }

    /// 没有登记簿可写，登记一律拒绝。
    fn register(
        &self,
        _registration: TaskRegistration,
        _cancel: Option<CancelHook>,
    ) -> Result<TaskRegistrationReceipt, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 没有登记簿可写，进度一律拒绝。
    fn progress(
        &self,
        _handle: &TaskHandle,
        _progress: TaskProgress,
    ) -> Result<TaskStatus, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 没有登记簿可写，结算一律拒绝。
    fn finish(
        &self,
        _handle: &TaskHandle,
        _result: TaskTerminalResult,
    ) -> Result<TaskStatus, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 没有登记簿可写，终止一律拒绝。
    fn stop(&self, _task_id: &TaskId, _origin: CancelOrigin) -> Result<TaskStatus, TaskError> {
        Err(TaskError::Unavailable)
    }
}

/// 这些用例不碰任务登记簿：台账的取消分支用恒不可用的端口，不会请求 `stop`。
fn ledger(signal: CancellationToken) -> MemberLedger {
    MemberLedger::new(signal, Arc::new(NoTasks))
}

/// 轮次等待的上限：只用来在实现不取消轮次时报错，而不是挂住。
const ROUND_TIMEOUT: Duration = Duration::from_secs(2);
/// 轮次轮询间隔。
const ROUND_POLL: Duration = Duration::from_millis(2);

/// 一个合成轮次：团队名固定，成员名与会话标识随入参变化。
fn round(member_name: &str) -> MemberRound {
    MemberRound {
        team_name: "team".to_owned(),
        member_name: member_name.to_owned(),
        session_id: SessionId::from(format!("session-{member_name}")),
        submission_id: "submission-0".to_owned(),
        task_id: None,
        started_at: Utc::now(),
    }
}

/// 永远挂起的结算 future：只有取消能让这一轮结束。
fn pending_settle() -> SettleFuture {
    Box::pin(std::future::pending::<()>())
}

/// 等一个成员的活跃轮次数到达期望值；超时直接失败。
async fn wait_rounds(ledger: &MemberLedger, member_name: &str, expected: u32) {
    let mut waited = Duration::ZERO;
    while waited < ROUND_TIMEOUT {
        if ledger.running_rounds("team", member_name) == expected {
            return;
        }
        tokio::time::sleep(ROUND_POLL).await;
        waited += ROUND_POLL;
    }
    panic!("the ledger did not reach {expected} running rounds in time");
}

#[tokio::test]
async fn cancelling_a_member_only_ends_that_members_rounds() {
    let mut ledger = ledger(CancellationToken::new());
    ledger
        .spawn(round("explorer"), pending_settle())
        .expect("the ledger accepts a round");
    ledger
        .spawn(round("explorer"), pending_settle())
        .expect("the ledger accepts a second round");
    ledger
        .spawn(round("reviewer"), pending_settle())
        .expect("the ledger accepts another member's round");

    let cancelled = ledger.cancel_member("team", "explorer");

    assert_eq!(cancelled, 2, "both of that member's rounds are cancelled");
    wait_rounds(&ledger, "explorer", 0).await;
    assert_eq!(
        ledger.running_rounds("team", "reviewer"),
        1,
        "another member's round keeps running"
    );

    // 幂等：已经取消过的令牌不重复计数，未知成员返回 0。
    assert_eq!(ledger.cancel_member("team", "explorer"), 0);
    assert_eq!(ledger.cancel_member("team", "ghost"), 0);

    // 收尾：把剩下的轮次也取消，避免未结束的监控任务留到测试结束。
    ledger.cancel_all();
    wait_rounds(&ledger, "reviewer", 0).await;
}

#[tokio::test]
async fn cancelling_an_unknown_member_cancels_nothing() {
    let mut ledger = ledger(CancellationToken::new());
    ledger
        .spawn(round("explorer"), pending_settle())
        .expect("the ledger accepts a round");

    assert_eq!(ledger.cancel_member("other-team", "explorer"), 0);

    ledger.cancel_all();
    wait_rounds(&ledger, "explorer", 0).await;
}

#[test]
fn roster_statuses_map_to_operation_statuses() {
    assert_eq!(
        operation_status(MemberStatus::Running),
        MemberOperationStatus::Running
    );
    assert_eq!(
        operation_status(MemberStatus::Idle),
        MemberOperationStatus::Idle
    );
    assert_eq!(
        operation_status(MemberStatus::ShutdownRequested),
        MemberOperationStatus::ShutdownRequested
    );
}

#[test]
fn a_fresh_convergence_report_claims_nothing() {
    let report = ConvergenceReport::default();

    assert_eq!(
        report,
        ConvergenceReport {
            roster: false,
            pointer: false,
            task: false,
        },
        "a report only claims what a step actually confirmed"
    );
}
