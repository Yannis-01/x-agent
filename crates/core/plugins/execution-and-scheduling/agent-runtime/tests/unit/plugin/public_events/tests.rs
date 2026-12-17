//! 运行时事件到 wire 结构的转换：对外事件名和载荷与迁移前一致。

use super::*;
use crate::{QueueConsumed, QueueSnapshot, QueuedInput};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentState, AgentStatus, ErrorPhase, InputOrigin, LoopError, LoopErrorReason,
    LoopOutcome, LoopStatus, RunId, UsageSummary, VisibilityStatus,
};
use core_contracts::{SessionId, TurnId};
use core_wire::events::session::EventSessionStateChangedPropertiesState;
use serde_json::json;

fn identity() -> AgentIdentity {
    AgentIdentity {
        session_id: SessionId::from("s"),
        ..Default::default()
    }
}

fn completed(outcome: LoopOutcome, abort_requested: bool) -> ev::AgentCompleted {
    ev::AgentCompleted {
        identity: identity(),
        run_id: RunId::new("run-1"),
        outcome,
        stop_reason: None,
        abort_requested,
        errors: Vec::new(),
        instance_error: None,
        agent_state: AgentState {
            status: VisibilityStatus::Idle,
            loop_status: LoopStatus::Idle,
            agent_status: AgentStatus::Idle,
        },
        usage: UsageSummary::default(),
        input_origin: InputOrigin::User,
    }
}

fn status(status: VisibilityStatus) -> ev::AgentStatusChanged {
    ev::AgentStatusChanged {
        identity: identity(),
        status,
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
    assert_eq!(
        reason(&completed(LoopOutcome::Completed, false)),
        json!("completed")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Failed, false)),
        json!("failed")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Interrupted, false)),
        json!("aborted")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Completed, true)),
        json!("aborted")
    );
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
    assert_eq!(
        serde_json::to_value(session_error(&payload)).unwrap(),
        json!({
            "sessionID": "s",
            "error": {
                "name": "UnknownError",
                "error_code": "ModelRequest:HandlerFailed",
                "data": {"message": "boom", "ref": "t"}
            },
            "result": "error",
            "final": true
        })
    );
}

/// 用户中止优先于模型流的取消记录，对外发布约定的中止载荷。
#[test]
fn requested_abort_publishes_aborted_session_error() {
    let mut payload = completed(LoopOutcome::Interrupted, true);
    let expected = json!({
        "sessionID": "s",
        "error": {
            "name": "MessageAbortedError",
            "error_code": "MessageAbortedError_001",
            "data": {"message": "Request was aborted."}
        },
        "result": "aborted"
    });

    payload.errors.push(LoopError {
        turn_id: Some(TurnId::from("t")),
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::Cancelled,
        message: "model stream cancelled before publication completed".into(),
        retryable: false,
    });
    assert_eq!(
        serde_json::to_value(session_error(&payload)).unwrap(),
        expected
    );

    // 运行也可能因内部原因中断，只有显式请求中止才标记为用户取消。
    payload.abort_requested = false;
    let error = serde_json::to_value(session_error(&payload)).unwrap();
    assert_eq!(error["error"]["error_code"], "ModelRequest:Cancelled");
    assert_eq!(error["result"], "error");

    payload.errors.clear();
    payload.abort_requested = true;
    assert_eq!(
        serde_json::to_value(session_error(&payload)).unwrap(),
        expected
    );
}

/// 恢复成功的运行不报告途中出过的错误。
///
/// # Brief
///
/// 运行结果为完成、记录里有一条上下文超限错误（已被响应式压缩恢复），断言没有
/// `session.error`。
#[test]
fn recovered_errors_are_not_reported_for_completed_runs() {
    let mut payload = completed(LoopOutcome::Completed, false);
    payload.errors.push(LoopError {
        turn_id: Some(TurnId::from("t")),
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::ContextLimitExceeded,
        message: "context_window_exceeded".into(),
        retryable: true,
    });

    assert!(session_error(&payload).is_none());
}

#[test]
fn reply_start_carries_the_assistant_message_head_and_parent() {
    let info = reply_started_info(
        &ev::LlmReplyStarted {
            session_id: SessionId::from("s"),
            run_id: RunId::new("run-1"),
            turn_id: TurnId::from("t"),
            message_id: "msg-1".into(),
            provider_id: "p".into(),
            model_id: "m".into(),
            mode: String::new(),
        },
        Some("parent"),
    );
    assert_eq!(info["id"], "msg-1");
    assert_eq!(info["sessionID"], "s");
    assert_eq!(info["role"], "assistant");
    assert_eq!(info["parentID"], "parent");
    assert_eq!(info["mode"], "normal");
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

fn queued_input(sequence: u64, text: &str) -> QueuedInput {
    QueuedInput {
        submission_id: format!("instance-s{sequence}"),
        text: text.to_owned(),
        queued_at_ms: 1_700_000_000_000 + sequence,
    }
}

#[test]
fn queued_snapshot_projects_items_to_wire_fields() {
    let properties = queued_command_snapshot(&QueueSnapshot {
        session_id: "s".into(),
        queue: vec![queued_input(1, "first"), queued_input(2, "second")],
    });

    assert_eq!(properties.session_id, "s");
    assert_eq!(properties.queue.len(), 2);
    assert_eq!(properties.queue[0].command_uuid, "instance-s1");
    assert_eq!(properties.queue[0].text, "first");
    assert_eq!(
        properties.queue[0].input_type, "prompt",
        "the runtime has no command input type"
    );
    assert_eq!(properties.queue[0].queued_at, 1_700_000_000_001.0);
    assert_eq!(properties.queue[1].command_uuid, "instance-s2");
}

#[test]
fn queued_consumed_projects_aligned_arrays() {
    let properties = queued_command_consumed(&QueueConsumed {
        session_id: "s".into(),
        items: vec![queued_input(3, "third"), queued_input(7, "seventh")],
    });

    assert_eq!(properties.session_id, "s");
    assert_eq!(properties.command_uuids, ["instance-s3", "instance-s7"]);
    assert_eq!(properties.texts, ["third", "seventh"]);
    assert_eq!(
        properties.queued_ats,
        [1_700_000_000_003.0, 1_700_000_000_007.0]
    );
}

/// 双轨验证：总线自挂监听（ingress）与注册器映射并存，同一事件只落一条账。
/// 载荷与会话不一致的事件被 ingress 拒收，只有注册器路径按信封外层路由落账——
/// 由此证明新路径在双轨期确实在跑。
#[tokio::test]
async fn envelope_events_publish_through_the_mapping_path_in_dual_track() {
    use agent_event_journal::{EventJournal, EventView};
    use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope as RuntimeEnvelope;
    use codeagent_plugin_plugin_framework::EventScopesPlugin;
    use codeagent_plugin_sdk_integration::plugin::public_events::{
        PublicEventAdapterConfig, PublicEventAdaptersPlugin, PublicEventMappingService,
    };
    use codeagent_plugin_sdk_integration::sse_event_bus::{
        EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin,
    };
    use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
    use cordis_plugin_sdk::{Event as _, InjectSpec, Runtime};
    use std::sync::Arc;

    fn chunk(session: &str) -> ev::LlmChunkReceived {
        ev::LlmChunkReceived {
            session_id: SessionId::from(session),
            run_id: RunId::from("r"),
            turn_id: TurnId::from("t"),
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            field: ev::LlmChunkField::Text,
            chunk: "你".into(),
            display_delta: None,
        }
    }

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes_plugin = context.plugin(EventScopesPlugin, ()).await.unwrap();
    scopes_plugin.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let bridge = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapters = context
        .plugin(PublicEventAdaptersPlugin, PublicEventAdapterConfig::default())
        .await
        .unwrap();
    adapters.ready().await.unwrap();
    let registrar = context
        .get::<PublicEventMappingService>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    context
        .inject(
            "test.agent-runtime-mappings",
            InjectSpec::none(),
            move |plugin_context| {
                let registrar = registrar.clone();
                async move {
                    registrar.register(&plugin_context, mappings())?;
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("agent-runtime-envelope-dual")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes.0.bind_session("bound", &workspace, 1).unwrap();
    // 双轨：同一事件两条路都接，同一编号只落一条。
    let matched = RuntimeEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e24",
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-17T00:00:00.003Z",
        chunk("bound"),
    )
    .with_session_id("bound")
    .with_visibility(ev::EventVisibility::Public);
    context
        .parallel::<ev::LlmChunkReceivedEvent>(matched)
        .await
        .unwrap();
    let records = journal
        .read(&EventView::workspace(workspace.clone()), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_type, ev::LlmChunkReceivedEvent::NAME);
    assert_eq!(records[0].event.session_id.as_deref(), Some("bound"));
    assert!(records[0].envelope.is_some());
    // 载荷与会话不一致：ingress 拒收，注册器路径按信封外层路由，仍落一条。
    let mismatched = RuntimeEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e25",
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-17T00:00:00.004Z",
        chunk("other"),
    )
    .with_session_id("bound")
    .with_visibility(ev::EventVisibility::Public);
    context
        .parallel::<ev::LlmChunkReceivedEvent>(mismatched)
        .await
        .unwrap();
    assert_eq!(journal.position(), 2);
    let records = journal
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].event.session_id.as_deref(), Some("bound"));
}
