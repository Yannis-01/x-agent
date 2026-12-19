//! 从公开服务验证未领取输入、取消与兼容性边界。
use agent_runtime_contracts::{
    execution_and_scheduling::*, services::execution_and_scheduling::AgentRuntimeService,
};
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use core_contracts::SessionId;
use session_state_contracts::*;

mod support;

/// 向固定会话提交一条普通文本。
fn request(text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        "session".into(),
        Prompt::text(text),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

/// 在没有 Agent 实例时先登记一个互斥命令。
fn compact(state: &SessionStateService) {
    state
        .api
        .enqueue(EnqueueRequest {
            session_id: "session".into(),
            id: "cmd-compact".into(),
            owner: "compact".into(),
            principal: "launcher".into(),
            source: WorkSource::Client,
            kind: WorkKind::Command("compact".into()),
            payload: WorkPayload::Command {
                intent: "manual".into(),
            },
            display: Some(WorkDisplay {
                text: "/compact".into(),
            }),
        })
        .unwrap();
}

/// 命令运行时会话没有 Run，取消只触发该次尝试的信号，不释放占用。
#[tokio::test]
async fn abort_command_without_instance_preserves_occupancy() {
    let fixture = support::context_test_context().await;
    let ctx = fixture.host.context();
    let _activation = ctx.plugin(AgentRuntimePlugin, None).await.unwrap();
    let state = ctx.lease::<SessionStateService>().unwrap();
    let runtime = ctx.lease::<RuntimeQueueService>().unwrap();
    let sid = SessionId::from("session");
    compact(&state);
    let agent = ctx.lease::<AgentRuntimeService>().unwrap();
    let (_, pending) = with_command_abort("launcher", agent.api.abort(&sid)).await;
    assert!(!pending);
    let command = state
        .api
        .acquire(AcquireRequest {
            session_id: sid.clone(),
            owner: "compact".into(),
            principal: "launcher".into(),
            target: AcquireTarget::Command {
                name: "compact".into(),
                intent: "manual".into(),
            },
        })
        .unwrap()
        .pop()
        .unwrap();
    let stale = agent.api.abort_run(&sid, "old-run".into()).await;
    assert_eq!(stale.unwrap_err(), AgentError::NotFound);
    assert!(!command.cancellation_token.is_cancelled());
    let (denied, matched) = with_command_abort("device:2", agent.api.abort(&sid)).await;
    assert_eq!(denied.unwrap_err(), AgentError::InvalidInput);
    assert!(!matched);
    assert!(!command.cancellation_token.is_cancelled());
    let (_, matched) = with_command_abort("launcher", agent.api.abort(&sid)).await;
    assert!(matched);
    assert!(command.cancellation_token.is_cancelled());
    let (_, repeated) = with_command_abort("launcher", agent.api.abort(&sid)).await;
    assert!(repeated);
    let view = runtime.api.runtime_status(&sid).unwrap();
    assert_eq!(view.active_run, None);
    assert_eq!(view.status, SessionStatus::Idle);
    assert_eq!(
        state.api.list(&sid).unwrap().items[0].status,
        WorkStatus::Running
    );
    state.api.release(command.work_token).unwrap();
    let (_, after) = with_command_abort("launcher", agent.api.abort(&sid)).await;
    assert!(!after);
}

/// 尚未领取的首项也有 waiter，撤销后再次结算不会覆盖终态。
#[tokio::test]
async fn pending_first_prompt_has_a_waiter_before_it_owns_a_run() {
    let fixture = support::context_test_context().await;
    let ctx = fixture.host.context();
    let _activation = ctx.plugin(AgentRuntimePlugin, None).await.unwrap();
    let state = ctx.lease::<SessionStateService>().unwrap();
    let runtime = ctx.lease::<AgentRuntimeService>().unwrap();
    let queue = ctx.lease::<RuntimeQueueService>().unwrap();
    let sid = SessionId::from("session");
    compact(&state);
    let receipt = runtime.api.run_agent(request("pending")).await.unwrap();
    assert_eq!(receipt.disposition, RunDisposition::Queued { position: 1 });
    assert_eq!(queue.api.runtime_status(&sid).unwrap().active_run, None);
    let mut wait = runtime.api.wait_submission(&sid, &receipt.submission_id);
    assert!(futures_util::poll!(&mut wait).is_pending());
    let removed = with_queue_principal("launcher", || {
        state.api.remove(&sid, &receipt.submission_id.to_string())
    })
    .unwrap();
    queue.api.settle_removed_prompt(&sid, &removed.id).unwrap();
    queue.api.settle_removed_prompt(&sid, &removed.id).unwrap();
    let report = wait.await.unwrap();
    assert_eq!(report.outcome, SubmissionOutcome::CancelledBeforeStart);
    assert!(report.run_id.is_none());
    assert_eq!(
        runtime
            .api
            .wait_submission(&sid, &receipt.submission_id)
            .await
            .unwrap(),
        report
    );
    assert_eq!(state.api.list(&sid).unwrap().items.len(), 1);
    runtime
        .api
        .shutdown(ShutdownMode::AbortActive)
        .await
        .unwrap();
}

/// 两次受理都被命令阻塞时，较晚到达的模型配置不能覆盖尚未启动的首项。
#[tokio::test]
async fn model_snapshot_survives_a_command_barrier() {
    let fixture = support::context_test_context().await;
    let state = fixture
        .host
        .context()
        .lease::<SessionStateService>()
        .unwrap();
    let (runtime, mut calls) =
        support::controlled_loop::controlled(&fixture, RuntimeConfig::default());
    let sid = SessionId::from("session");
    compact(&state);
    for name in ["first", "second"] {
        let mut input = request(name);
        input.agent_options.presenter.model = Some(ModelRef::new("provider", name));
        runtime.run_agent(input).await.unwrap();
    }
    assert!(calls.try_recv().is_err());
    with_queue_principal("launcher", || state.api.remove(&sid, &"cmd-compact".into())).unwrap();
    for name in ["first", "second"] {
        let call = tokio::time::timeout(std::time::Duration::from_secs(5), calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.input.prompt.text, name);
        assert_eq!(
            call.input.agent_context.presenter.model,
            Some(ModelRef::new("provider", name))
        );
        call.complete();
    }
    runtime.get(&sid).unwrap().wait_idle().await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 首项写入明确失败时撤下队列项，不发布消费，也不无限重放。
#[tokio::test]
async fn rejected_append_is_terminal_and_not_consumed() {
    let host = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let (_, sessions) = support::loop_services::publish_session_backed_context(&host).await;
    sessions.refuse_appends();
    let ctx = host.context();
    let _activation = ctx.plugin(AgentRuntimePlugin, None).await.unwrap();
    let state = ctx.lease::<SessionStateService>().unwrap();
    let runtime = ctx.lease::<AgentRuntimeService>().unwrap();
    let (observer, _fiber) =
        support::loop_services::loop_context(&host, cordis_plugin_sdk::InjectSpec::none()).await;
    let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
    let _guard = observer
        .on(cordis_plugin_sdk::Listener::<
            codeagent_plugin_agent_runtime::QueueConsumedEvent,
        >::sync(move |_, _| {
            send.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    let sid = SessionId::from("session");
    let receipt = runtime.api.run_agent(request("reject")).await.unwrap();
    let report = runtime
        .api
        .wait_submission(&sid, &receipt.submission_id)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome,SubmissionOutcome::Executed(run) if run.outcome==LoopOutcome::Failed)
    );
    assert!(received.try_recv().is_err());
    assert!(state.api.list(&sid).unwrap().items.is_empty());
    assert!(sessions.appended().is_empty());
}

/// 文本附件链无法表达多模态片段时，拒绝提交，不能只保留正文。
#[tokio::test]
async fn unsupported_parts_are_not_silently_truncated() {
    let fixture = support::context_test_context().await;
    let (runtime, mut calls) =
        support::controlled_loop::controlled(&fixture, RuntimeConfig::default());
    let mut input = request("inspect");
    input.prompt.parts.push(PromptPart::File {
        id: None,
        media_type: "image/png".into(),
        filename: None,
        url: "local".into(),
        source: None,
    });
    assert_eq!(
        runtime.run_agent(input).await.unwrap_err(),
        AgentError::InvalidInput
    );
    assert!(calls.try_recv().is_err());
    assert!(runtime.list().unwrap().is_empty());
}
