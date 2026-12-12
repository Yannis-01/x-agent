//! 复用现有业务事件桥接声明式 hook：MCP 问询、配置否决、停止失败通知。
//! 这些挂点已由 owning crate 发布，hook-management 只做协议转换与消费。
use crate::hooks::HooksHandle;
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::{
    LoopLifecycleStage,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use context_management_contracts::session_management::compact::PreCompactDecision;
use context_management_contracts::session_management::service::compact::{
    CompactPostCompactEvent, CompactPreCompactEvent,
};
use context_management_contracts::DecisionAction;
use agent_runtime_contracts::execution_and_scheduling::r#loop::LoopOutcome;
use agent_runtime_contracts::services::execution_and_scheduling::events::AgentCompletedEvent;
use configuration_and_feature_flags_contracts::services::settings_events::{
    ReviewSettingsChange, SettingsChange,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use hook_management_contracts::{ExecuteCodeAgentHookRequest, HookDecision, HookOutcome};
use mcp_contracts::hooks::{
    ElicitationArgs, ElicitationDecision, ElicitationResultArgs, ElicitationResultWaterfall,
    ElicitationWaterfall,
};
use mcp_contracts::status::ElicitationAction;
use serde_json::json;
use std::{io, time::Duration};

const BUDGET: Duration = Duration::from_secs(10);

fn request(
    hook_name: &str,
    session_id: String,
    input: serde_json::Value,
) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: hook_name.into(),
        cwd: std::env::current_dir().unwrap_or_default(),
        session_id,
        input,
        managed: false,
        decision_only: false,
        budget: BUDGET,
        non_interactive: true,
    }
}

fn elicitation_decision(
    batch: &hook_management_contracts::HookBatchResult,
) -> Option<ElicitationDecision> {
    for result in &batch.results {
        let Some(action) = &result.effects.elicitation_action else {
            continue;
        };
        let action = match action.as_str() {
            "accept" => ElicitationAction::Accept,
            "decline" => ElicitationAction::Decline,
            "cancel" => ElicitationAction::Cancel,
            _ => continue,
        };
        let content = result
            .effects
            .elicitation_content
            .clone()
            .or_else(|| result.effects.elicitation_response.clone());
        return Some(ElicitationDecision { action, content });
    }
    None
}

pub(super) fn register(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    sessions: Option<cordis_plugin_sdk::ServiceRef<context_management_contracts::session::service::SessionService>>,
    registry: std::sync::Arc<super::watch::WatchRegistry>,
) -> io::Result<()> {
    // PreCompact：compact 的 pre/compact waterfall。hook 否决 → Abort；纯文本 stdout →
    // custom_instructions_override（追加在用户指令之后）。
    let pre_engine = engine.clone();
    let pre_sessions = sessions.clone();
    ctx.on(
        Listener::<CompactPreCompactEvent>::around(move |_, payload, next| {
            let engine = pre_engine.clone();
            let sessions = pre_sessions.clone();
            Box::pin(async move {
                let session_id = payload.session_id.to_string();
                let req = request(
                    "PreCompact",
                    session_id.clone(),
                    json!({
                        "trigger": format!("{:?}", payload.trigger),
                        "custom_instructions": payload.custom_instructions,
                        "message_count": payload.messages.len(),
                    }),
                );
                let batch = super::event_result(&engine, req).await;
                super::tool_runtime::emit_context_reminder(
                    sessions.as_ref(),
                    &session_id,
                    "PreCompact",
                    &batch.additional_contexts,
                )
                .await;
                if batch.decision == Some(HookDecision::Deny)
                    || !batch.blocking_errors.is_empty()
                {
                    return Ok(PreCompactDecision {
                        action: DecisionAction::Abort,
                        custom_instructions_override: None,
                        provided_result: None,
                    });
                }
                let hook_text = batch
                    .results
                    .iter()
                    .find_map(|r| r.custom_instructions.clone())
                    .filter(|text| !text.trim().is_empty());
                if let Some(text) = hook_text {
                    let combined = match payload.custom_instructions.clone() {
                        Some(base) => format!("{base}\n{text}"),
                        None => text,
                    };
                    return Ok(PreCompactDecision {
                        action: DecisionAction::Final,
                        custom_instructions_override: Some(combined),
                        provided_result: None,
                    });
                }
                next.run(payload).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // PostCompact：先接触发（副作用/审计）；展示通道待接，决策不参与（仅 Final）。
    let post_engine = engine.clone();
    ctx.on(
        Listener::<CompactPostCompactEvent>::around(move |_, payload, next| {
            let engine = post_engine.clone();
            Box::pin(async move {
                let req = request(
                    "PostCompact",
                    payload.session_id.to_string(),
                    json!({
                        "trigger": format!("{:?}", payload.trigger),
                        "message_count": payload.messages.len(),
                    }),
                );
                let _batch = super::event_result(&engine, req).await;
                next.run(payload).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // CwdChanged：session-meta-cwd 在 cd 完成后发射 session/cwd_change（notify），
    // 桥接为 CwdChanged hook；出参 watchPaths 同步 fs watch、additionalContext 注入。
    let cwd_engine = engine.clone();
    let cwd_sessions = sessions.clone();
    let cwd_registry = registry;
    ctx.on(
        Listener::<context_management_contracts::session::service::session_meta_cwd::SessionCwdChangeEvent>::observer(
            move |_, payload| {
                let engine = cwd_engine.clone();
                let sessions = cwd_sessions.clone();
                let registry = cwd_registry.clone();
                async move {
                    let session = payload.session_id.to_string();
                    let req = request(
                        "CwdChanged",
                        session.clone(),
                        json!({
                            "old_cwd": payload.previous_directory,
                            "new_cwd": payload.directory,
                            "reason": serde_json::Value::Null,
                        }),
                    );
                    let batch = super::event_result(&engine, req).await;
                    super::tool_runtime::emit_context_reminder(
                        sessions.as_ref(),
                        &session,
                        "CwdChanged",
                        &batch.additional_contexts,
                    )
                    .await;
                    let paths: Vec<String> = batch
                        .results
                        .iter()
                        .filter_map(|r| r.effects.watch_paths.clone())
                        .flatten()
                        .collect();
                    if !paths.is_empty() {
                        registry.sync(&session, &paths).await;
                    }
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // SubagentStart/Stop：loop.lifecycle 载荷带 agent_context（含 parent_agent_id），
    // 过滤子代理后在 BeforeLoopStart / BeforeLoopEnd 触发。
    let subagent = engine.clone();
    let subagent_sessions = sessions.clone();
    ctx.on(
        Listener::<LoopLifecycleWaterfall>::around(move |_, hook, next| {
            let engine = subagent.clone();
            let sessions = subagent_sessions.clone();
            Box::pin(async move {
                let agent = &hook.payload.agent_context;
                if agent.parent_agent_id.is_some() {
                    let (name, extra) = match hook.stage {
                        LoopLifecycleStage::BeforeLoopStart => ("SubagentStart", json!({})),
                        LoopLifecycleStage::BeforeLoopEnd => {
                            ("SubagentStop", json!({ "stop_hook_active": false }))
                        }
                        _ => return next.run(hook).await,
                    };
                    let mut input = json!({
                        "agent_id": agent.agent_id.to_string(),
                        "agent_type": agent.agent_type,
                        "parent_agent_id": agent.parent_agent_id.as_ref().map(|p| p.to_string()),
                    });
                    if let (Some(obj), Some(extra_obj)) = (input.as_object_mut(), extra.as_object()) {
                        for (k, v) in extra_obj {
                            obj.insert(k.clone(), v.clone());
                        }
                    }
                    let session = hook.session_id.to_string();
                    let req = request(name, session.clone(), input);
                    let batch = super::event_result(&engine, req).await;
                    super::tool_runtime::emit_context_reminder(
                        sessions.as_ref(),
                        &session,
                        name,
                        &batch.additional_contexts,
                    )
                    .await;
                }
                next.run(hook).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // Elicitation：问询交给用户之前；hook 给出决定则直接答复服务器。
    let elicitation = engine.clone();
    ctx.on(
        Listener::<ElicitationWaterfall>::around(move |_, args: ElicitationArgs, next| {
            let engine = elicitation.clone();
            Box::pin(async move {
                let req = request(
                    "Elicitation",
                    args.session_id.to_string(),
                    json!({
                        "mcp_server_name": args.mcp_server_name,
                        "elicitation_id": args.elicitation_id,
                        "message": args.message,
                        "url": args.url,
                        "requested_schema": args.requested_schema,
                    }),
                );
                let batch = super::event_result(&engine, req).await;
                if let Some(decision) = elicitation_decision(&batch) {
                    return Ok(Some(decision));
                }
                next.run(args).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // ElicitationResult：用户答复送回服务器之前；hook 可改写 action/content。
    let result_engine = engine.clone();
    ctx.on(
        Listener::<ElicitationResultWaterfall>::around(move |_, args: ElicitationResultArgs, next| {
            let engine = result_engine.clone();
            Box::pin(async move {
                let req = request(
                    "ElicitationResult",
                    args.session_id.to_string(),
                    json!({
                        "mcp_server_name": args.mcp_server_name,
                        "elicitation_id": args.elicitation_id,
                        "action": format!("{:?}", args.action).to_lowercase(),
                        "content": args.content,
                    }),
                );
                let batch = super::event_result(&engine, req).await;
                if let Some(mut decision) = elicitation_decision(&batch) {
                    if decision.content.is_none() {
                        decision.content = args.content.clone();
                    }
                    return Ok(decision);
                }
                next.run(args).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // Settings queries the last accepted policy before publishing an external edit.
    let review = engine.clone();
    ctx.on(
        Listener::<ReviewSettingsChange>::responder(move |_, change: SettingsChange| {
            let engine = review.clone();
            async move {
                let Some(request) = super::session::config_change_request(change) else {
                    return Ok(None);
                };
                // ConfigChanged is queued separately. Read the latest accepted snapshot
                // before review, even if an older notification is still in flight.
                // A failed reload leaves the last usable policy in place.
                if engine
                    .0
                    .prepare_settings(None, &request.cwd, true)
                    .await
                    .is_err()
                {
                    tracing::warn!("hook.settings_refresh_failed");
                }
                let batch = super::event_result(&engine, request).await;
                Ok(Some(match batch.outcome {
                    HookOutcome::Blocked => 2,
                    HookOutcome::Failed => 1,
                    HookOutcome::Success => 0,
                }))
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // StopFailure：Run 结算为失败时通知；复用 agent.completed，过滤 Failed。
    let stop_failure = engine.clone();
    ctx.on(
        Listener::<AgentCompletedEvent>::observer(move |_, envelope| {
            let engine = stop_failure.clone();
            async move {
                let payload = &envelope.properties;
                if payload.outcome != LoopOutcome::Failed {
                    return Ok(());
                }
                let req = request(
                    "StopFailure",
                    payload.identity.session_id.to_string(),
                    json!({
                        "error": payload.errors.first().map(|e| format!("{e:?}")),
                        "stop_reason": payload.stop_reason.as_ref().map(|r| format!("{r:?}")),
                        "abort_requested": payload.abort_requested,
                    }),
                );
                let _batch = super::event_result(&engine, req).await;
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;
    Ok(())
}
