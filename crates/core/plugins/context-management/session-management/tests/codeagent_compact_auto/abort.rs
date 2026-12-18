//! Run 被受理中止后 compact-auto 取消它在途的自动压缩。
//!
//! agent loop 在 `BeforeTurnStart` 上等待压缩返回：压缩不结束，Run 的中止就停不下来。
//! 压缩替身与主流程一致，在请求令牌被取消时以 `Aborted` 结束。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentState, AgentStatus, LoopStatus, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentAbortingEvent, AgentLifecycle, LoopAbortingEvent,
};
use cordis_plugin_sdk::Context;
use support::agent_runtime_events::lifecycle_event;

/// 按 agent-runtime 受理中止时的发布方式构造 `run` 这条 Run 的生命周期通知。
fn aborting(session: &SessionId, run: &str) -> AgentLifecycle {
    AgentLifecycle {
        identity: AgentIdentity {
            session_id: session.clone(),
            ..AgentIdentity::default()
            ..Default::default()
        },
        agent_state: AgentState {
            status: VisibilityStatus::Busy,
            loop_status: LoopStatus::Interrupting,
            agent_status: AgentStatus::Aborting,
        },
        run_id: Some(RunId::new(run)),
        agent_kind: None,
    }
}

/// 发布一条表示「`run` 已被受理中止」的 `E` 通知。
async fn abort_run<E>(root: &Context, session: &SessionId, run: &str)
where
    E: Event<Args = EventEnvelope<AgentLifecycle>>,
{
    root.emit::<E>(lifecycle_event(E::NAME, aborting(session, run)))
        .unwrap();
}

/// 让下一次压缩请求停在引擎里，直到用例放行返回的闸门。
async fn hold_next_compaction(harness: &Harness) -> tokio::sync::oneshot::Sender<()> {
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);
    release
}

/// 开始一轮，它的自动压缩停在引擎里；返回这一轮的生命周期句柄。
async fn turn_held_in_engine(
    harness: &Harness,
    session: &SessionId,
    turn: &str,
) -> tokio::task::JoinHandle<bool> {
    let root = harness.root.clone();
    let waiting_session = session.clone();
    let turn_name = turn.to_owned();
    let turn =
        tokio::spawn(async move { before_turn_start(&root, &waiting_session, &turn_name).await });
    assert!(
        wait_for_requests(&harness.compact, 1).await,
        "the turn start should request the compaction"
    );
    assert!(
        !turn.is_finished(),
        "the turn was released before the engine settled"
    );
    turn
}

/// 等待一轮的生命周期结束，返回链尾（随后的上下文装配）是否已执行。
async fn settle_turn(turn: tokio::task::JoinHandle<bool>) -> bool {
    tokio::time::timeout(Duration::from_secs(5), turn)
        .await
        .expect("the turn start should finish")
        .unwrap()
}

/// 在途压缩停在引擎里时发布 `E`：轮次开始必须在引擎放行前返回，压缩以 `Aborted` 结束。
async fn abort_releases_the_turn_start<E>()
where
    E: Event<Args = EventEnvelope<AgentLifecycle>>,
{
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");
    let _release = hold_next_compaction(&harness).await;
    let turn = turn_held_in_engine(&harness, &session, "r/1").await;

    abort_run::<E>(&harness.root, &session, "r").await;

    // 引擎始终没有放行：轮次开始只能因为压缩被中止而返回。
    assert!(settle_turn(turn).await);
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
}

/// Run 被受理中止时 agent-runtime 发布 `agent.aborting`。
#[tokio::test]
async fn agent_aborting_releases_the_turn_start_without_waiting_for_the_engine() {
    abort_releases_the_turn_start::<AgentAbortingEvent>().await;
}

/// Loop 正在运行时实例被立即关闭，agent-runtime 只发布 `loop.aborting`。
#[tokio::test]
async fn loop_aborting_releases_the_turn_start_without_waiting_for_the_engine() {
    abort_releases_the_turn_start::<LoopAbortingEvent>().await;
}

/// 中止按 Run 归属：别的 Run 被中止不打断当前 Run 的压缩。
#[tokio::test]
async fn aborting_another_run_keeps_waiting_for_the_engine() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");
    let release = hold_next_compaction(&harness).await;
    let turn = turn_held_in_engine(&harness, &session, "r/1").await;

    abort_run::<AgentAbortingEvent>(&harness.root, &session, "another-run").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !turn.is_finished(),
        "another run's abort must not release the turn start"
    );

    release.send(()).unwrap();
    assert!(settle_turn(turn).await);
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Auto);
    assert_eq!(ended[0].summary_text.as_deref(), Some("summary"));
}

/// 中止早于压缩登记到达：同一 Run 内更晚开始的压缩拿到已取消的令牌，不等待引擎，
/// 过程事件仍然成对发布。
#[tokio::test]
async fn an_abort_before_the_compaction_starts_skips_the_engine() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");
    let _release = hold_next_compaction(&harness).await;
    abort_run::<AgentAbortingEvent>(&harness.root, &session, "r").await;

    // 引擎不会放行：压缩若进入引擎并等待，这一轮就不会返回。
    let reached_tail = tokio::time::timeout(
        Duration::from_secs(5),
        before_turn_start_of_run(&harness.root, &session, "r/1", "r"),
    )
    .await
    .expect("a compaction that starts after the abort must not wait for the engine");
    assert!(reached_tail);

    assert_eq!(harness.compact.requests().len(), 1);
    assert_eq!(harness.started.lock().unwrap().len(), 1);
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
}

/// 中止记录按 Run 归属：同一会话的新 Run 达到阈值时照常压缩。
#[tokio::test]
async fn a_new_run_is_not_affected_by_an_earlier_abort() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");
    let _release = hold_next_compaction(&harness).await;
    abort_run::<AgentAbortingEvent>(&harness.root, &session, "r").await;
    assert!(
        tokio::time::timeout(
            Duration::from_secs(5),
            before_turn_start_of_run(&harness.root, &session, "r/1", "r")
        )
        .await
        .expect("the aborted run's compaction should end at once")
    );

    // 新 Run 的轮次开始照常压缩：闸门已被上一次请求取走，引擎直接成功。
    assert!(
        before_turn_start_of_run(&harness.root, &session, "r2/1", "r2").await,
        "the new run's turn start should reach the context assembly"
    );
    assert_eq!(harness.compact.requests().len(), 2);
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 2);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[1].reason, CompactionEndReason::Auto);
    assert_eq!(ended[1].summary_text.as_deref(), Some("summary"));
}
