//! Runtime listeners for memory-owned extraction forks.
//!
//! The extraction prompts carry an internal marker. The `AgentLoopStartEvent`
//! listener recognizes only marked child sessions, clears inherited parent
//! history once, and records the fork's tool policy. `ToolBeforeEvent` guards
//! tool execution against that policy. Loop end, agent disposal, and session
//! close remove the recorded state.

use std::{io, sync::Arc};

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentDisposedEvent, AgentLoopStartEvent, LoopLifecycleWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session::{MessageExt, MessageRange};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_plugin_sdk::{CallbackError, Listener, ListenerOptions, PluginRunContext};
use tool_execution_contracts::{PreToolDecision, ToolBeforeEvent, ToolBeforeRequest};
use tracing::warn;

use crate::memory_auto_workspace::{can_use_tool, resolve_write_path};
use crate::memory_extraction::{
    ExtractionForkGuard, ExtractionKind, extraction_marker, message_has_marker,
    parse_extraction_marker,
};
use context_management_contracts::memory::MemoryToolDecision;

/// Register extraction-fork listeners for one memory feature.
pub(crate) fn register_extraction_guard(
    context: &PluginRunContext,
    kind: ExtractionKind,
    guard: Arc<ExtractionForkGuard>,
    sessions: Option<Arc<SessionService>>,
) -> io::Result<()> {
    register_loop_start(context, kind, Arc::clone(&guard), sessions)?;
    register_tool_gate(context, Arc::clone(&guard))?;
    register_lifecycle_cleanup(context, guard)?;
    Ok(())
}

fn register_loop_start(
    context: &PluginRunContext,
    kind: ExtractionKind,
    guard: Arc<ExtractionForkGuard>,
    sessions: Option<Arc<SessionService>>,
) -> io::Result<()> {
    context
        .on(
            Listener::<AgentLoopStartEvent>::observer(move |_, payload| {
                let guard = Arc::clone(&guard);
                let sessions = sessions.clone();
                async move {
                    let agent = &payload.properties.agent_context;
                    let Some(policy) = parse_extraction_marker(&agent.system_prompt) else {
                        return Ok::<(), CallbackError>(());
                    };
                    if policy.kind != kind {
                        return Ok::<(), CallbackError>(());
                    }
                    let session_id = payload.properties.session_id.clone();
                    let session_key = session_id.to_string();
                    guard.register(&session_key, policy.clone());
                    if guard.cleanup_pending(&session_key) {
                        let marker = extraction_marker(
                            policy.kind,
                            &policy.memory_dir,
                            &policy.workspace_dir,
                        );
                        match sessions.as_deref() {
                            Some(sessions) => {
                                match cleanup_inherited_history(sessions, &session_id, &marker)
                                    .await
                                {
                                    Ok(()) => guard.mark_cleaned(&session_key),
                                    Err(error) => warn!(
                                        target: "codeagent_memory_extraction",
                                        session_id = %session_key,
                                        %error,
                                        "memory_extraction_history_cleanup_failed"
                                    ),
                                }
                            }
                            None => warn!(
                                target: "codeagent_memory_extraction",
                                session_id = %session_key,
                                "memory_extraction_session_service_missing"
                            ),
                        }
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(io::Error::other)
}

async fn cleanup_inherited_history(
    sessions: &SessionService,
    session_id: &SessionId,
    marker: &str,
) -> Result<(), String> {
    let view = sessions
        .api
        .get_session_messages(session_id, None)
        .map_err(|error| format!("{error:?}"))?;
    let task_index = view
        .messages
        .iter()
        .rposition(|message| message_has_marker(message, marker));
    match task_index {
        Some(index) if index > 0_usize => {
            let start = view.messages[0].head().id.clone();
            let end = view.messages[index - 1_usize].head().id.clone();
            sessions
                .api
                .delete_message(session_id, MessageRange { start, end }, None)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        Some(_) => {}
        None => {
            sessions
                .api
                .reset_messages(session_id)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
    }
    Ok(())
}

fn register_tool_gate(
    context: &PluginRunContext,
    guard: Arc<ExtractionForkGuard>,
) -> io::Result<()> {
    context
        .on(
            Listener::<ToolBeforeEvent>::around(move |_, request: ToolBeforeRequest, next| {
                let guard = Arc::clone(&guard);
                Box::pin(async move {
                    let input = request.input();
                    let session_key = input.caller().session_id().to_string();
                    let Some(policy) = guard.policy_for_session(&session_key) else {
                        return next.run(request).await;
                    };
                    let tool_name = input.call().name.as_str();
                    let effective = resolve_write_path(
                        tool_name,
                        input.effective_arguments(),
                        &policy.workspace_dir,
                    );
                    match can_use_tool(tool_name, &effective, &policy.memory_dir) {
                        MemoryToolDecision::Allow => next.run(request).await,
                        MemoryToolDecision::Deny { message } => Ok(PreToolDecision::Deny {
                            reason: message,
                            code: None,
                        }),
                    }
                })
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(io::Error::other)
}

fn register_lifecycle_cleanup(
    context: &PluginRunContext,
    guard: Arc<ExtractionForkGuard>,
) -> io::Result<()> {
    let loop_guard = Arc::clone(&guard);
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                if matches!(args.stage, LoopLifecycleStage::BeforeLoopEnd) {
                    loop_guard.remove_session(&args.session_id.to_string());
                }
                Box::pin(async move { next.run(args).await })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    let disposed_guard = Arc::clone(&guard);
    context
        .on(Listener::<AgentDisposedEvent>::observer(move |_, payload| {
            disposed_guard.remove_session(&payload.properties.identity.session_id.to_string());
            async { Ok::<(), CallbackError>(()) }
        })
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    let closed_guard = guard;
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                closed_guard.remove_session(&session_id.to_string());
                async { Ok::<(), CallbackError>(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}
