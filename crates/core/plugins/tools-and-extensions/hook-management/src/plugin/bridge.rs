//! 复用现有业务事件桥接声明式 hook：MCP 问询、配置否决、停止失败通知。
//! 这些挂点已由 owning crate 发布，hook-management 只做协议转换与消费。
use crate::hooks::HooksHandle;
use agent_runtime_contracts::execution_and_scheduling::r#loop::LoopOutcome;
use agent_runtime_contracts::execution_and_scheduling::{Continuation, InputOrigin};
use agent_runtime_contracts::services::execution_and_scheduling::events::AgentCompletedEvent;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopContinuationWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall, MessageDisplayInput,
    MessageDisplayWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::{
    LoopContinuationInput, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ReviewSettingsChange, SettingsChange,
};
use context_management_contracts::DecisionAction;
use context_management_contracts::session_management::compact::PreCompactDecision;
use context_management_contracts::session_management::service::compact::{
    CompactPostCompactEvent, CompactPreCompactEvent,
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

/// Notification 纯通知桥接：fire-and-forget 执行 NotificationHook，
/// 不阻塞 elicitation 主链、不消费出参（3.x executeNotificationHooks 语义）。
fn spawn_notification(engine: &HooksHandle, session_id: String, kind: &str, message: String) {
    let engine = engine.clone();
    let req = request(
        "Notification",
        session_id,
        json!({
            "message": message,
            "notification_type": kind,
            "title": serde_json::Value::Null,
        }),
    );
    tokio::spawn(async move {
        super::notify(&engine, req).await;
    });
}

pub(super) fn register(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    sessions: Option<
        cordis_plugin_sdk::ServiceRef<
            context_management_contracts::session::service::SessionService,
        >,
    >,
    registry: std::sync::Arc<super::watch::WatchRegistry>,
    gate: std::sync::Arc<super::session::SessionStartGate>,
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
                if batch.decision == Some(HookDecision::Deny) || !batch.blocking_errors.is_empty() {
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

    // PostCompact：旧语义出参仅用于 TUI 展示（userDisplayMessage），不写转录、不否决压缩。
    // 这里触发 hook 并留存展示文本；真正展示通道待 owning 提供，故不参与 post/compact 决策。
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
                        "compact_summary": payload.candidate.raw_summary,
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
    ctx.on(Listener::<
        context_management_contracts::session::service::session_meta_cwd::SessionCwdChangeEvent,
    >::observer(move |_, payload| {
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
    })
    .options(ListenerOptions::global()))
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
                    if let (Some(obj), Some(extra_obj)) = (input.as_object_mut(), extra.as_object())
                    {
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
    ctx.on(Listener::<ElicitationResultWaterfall>::around(
        move |_, args: ElicitationResultArgs, next| {
            let engine = result_engine.clone();
            Box::pin(async move {
                let session = args.session_id.to_string();
                let server = args.mcp_server_name.clone();
                let elicitation_id = args.elicitation_id.clone().unwrap_or_default();
                let action = format!("{:?}", args.action).to_lowercase();
                // Notification 桥接（fire-and-forget）：用户响应点，不阻塞主链。
                spawn_notification(
                    &engine,
                    session.clone(),
                    "elicitation_response",
                    format!(
                        "MCP server \"{server}\" elicitation {elicitation_id} response: {action}"
                    ),
                );
                let req = request(
                    "ElicitationResult",
                    session.clone(),
                    json!({
                        "mcp_server_name": server,
                        "elicitation_id": args.elicitation_id,
                        "action": action,
                        "content": args.content,
                    }),
                );
                let batch = super::event_result(&engine, req).await;
                let outcome = if let Some(mut decision) = elicitation_decision(&batch) {
                    if decision.content.is_none() {
                        decision.content = args.content.clone();
                    }
                    Ok(decision)
                } else {
                    next.run(args).await
                };
                // Notification 桥接：结果链完成≈问询完成点（elicitation_complete）。
                spawn_notification(
                    &engine,
                    session,
                    "elicitation_complete",
                    format!(
                        "MCP server \"{server}\" confirmed elicitation {elicitation_id} complete"
                    ),
                );
                outcome
            })
        },
    )
    .options(ListenerOptions::global()))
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

    // Stop：续推 waterfall 在模型无工具调用（正常停止）与出错重试时都会派发，
    // 用 error 区分；只在正常停止（error 为空）执行 Stop hook，出错轮次交给重试决策。
    let stop = engine.clone();
    ctx.on(Listener::<LoopContinuationWaterfall>::around(
        move |_, input: LoopContinuationInput, next| {
            let engine = stop.clone();
            Box::pin(async move {
                if input.error.is_some() {
                    return next.run(input).await;
                }
                let req = request(
                    "Stop",
                    input.session_id.to_string(),
                    json!({
                        "stop_hook_active": false,
                        "turn_count": input.turn_count,
                        "tool_call_count": input.tool_call_count,
                    }),
                );
                let batch = super::event_result(&engine, req).await;
                if let Some(continuation) = stop_continuation(&batch) {
                    return Ok(continuation);
                }
                next.run(input).await
            })
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    // UserPromptSubmit：Agent Runtime 在输入落库前派发 loop.prompt，按 origin=User 闸门。
    // 已知偏差：Runtime 目前把子代理/团队派发与静默通知的 origin 也置为 User，
    // 故它们暂会一并触发；区分来源属 agent-runtime 待修缺陷，不在本插件契约内处理。
    let ups_engine = engine.clone();
    let ups_sessions = sessions.clone();
    let ups_gate = gate.clone();
    ctx.on(
        Listener::<LoopPromptWaterfall>::around(move |_, input: LoopPromptArgs, next| {
            let engine = ups_engine.clone();
            let sessions = ups_sessions.clone();
            let gate = ups_gate.clone();
            Box::pin(async move {
                let session = input.session_id.to_string();
                // 首轮屏障：等待本会话 SessionStart/Setup 完成，再走 UserPromptSubmit。
                gate.wait(&session, Duration::from_secs(10)).await;
                // 兜底：不经过 session-controller 的入口（-p/sidecar）在此跑 Setup(init)。
                if !gate.setup_done(&session) {
                    let cwd = std::env::current_dir().unwrap_or_default();
                    let _batch = super::session::run_setup_hook(
                        &engine,
                        &session,
                        &cwd,
                        json!({ "workspace": cwd, "trigger": "init" }),
                    )
                    .await;
                    gate.mark_setup_done(&session);
                }
                if !matches!(input.origin, InputOrigin::User) {
                    return next.run(input).await;
                }
                let prompt = input.prompt.text.clone();
                let req = request(
                    "UserPromptSubmit",
                    session.clone(),
                    json!({ "prompt": prompt }),
                );
                let batch = super::event_result(&engine, req).await;
                if batch.decision == Some(HookDecision::Deny) || !batch.blocking_errors.is_empty() {
                    let reason = batch
                        .blocking_errors
                        .first()
                        .cloned()
                        .or_else(|| batch.results.iter().find_map(|r| r.reason.clone()))
                        .unwrap_or_else(|| "UserPromptSubmit hook blocked the prompt.".into());
                    return Ok(LoopPromptOutput::Abort {
                        reason: Some(reason),
                    });
                }
                super::tool_runtime::emit_context_reminder(
                    sessions.as_ref(),
                    &session,
                    "UserPromptSubmit",
                    &batch.additional_contexts,
                )
                .await;
                next.run(input).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // MessageDisplay：流式文本展示前可等待变换；hook displayContent → Some 替换展示文本。
    let md_engine = engine.clone();
    ctx.on(Listener::<MessageDisplayWaterfall>::around(
        move |_, input: MessageDisplayInput, next| {
            let engine = md_engine.clone();
            Box::pin(async move {
                let req = request(
                    "MessageDisplay",
                    input.session_id.to_string(),
                    json!({
                        "delta": input.delta,
                        "final": input.final_batch,
                        "message_id": input.message_id,
                        "part_id": input.part_id,
                    }),
                );
                let batch = super::event_result(&engine, req).await;
                if let Some(display) = batch
                    .results
                    .iter()
                    .find_map(|r| r.effects.display_content.clone())
                {
                    return Ok(Some(display));
                }
                next.run(input).await
            })
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

/// Stop hook 出参 → 续推决定。方言转换：Stop 的 Deny 表示“阻止停止”=要求续推，
/// Allow 表示“允许停止”；continue:false 直接停止；blockingError/additionalContext 作为续推反馈。
fn stop_continuation(batch: &hook_management_contracts::HookBatchResult) -> Option<Continuation> {
    let feedback = batch
        .blocking_errors
        .first()
        .cloned()
        .or_else(|| batch.additional_contexts.first().cloned())
        .or_else(|| batch.results.iter().find_map(|r| r.reason.clone()));
    if batch.stop_loop {
        return Some(Continuation {
            is_continue: false,
            source: "hook".into(),
            reason: batch
                .results
                .iter()
                .find_map(|r| r.stop_reason.clone())
                .unwrap_or_else(|| "Stop hook requested stop.".into()),
            input: None,
        });
    }
    if !batch.blocking_errors.is_empty() || batch.decision == Some(HookDecision::Deny) {
        return Some(Continuation {
            is_continue: true,
            source: "hook".into(),
            reason: "Stop hook blocked stopping.".into(),
            input: feedback,
        });
    }
    if batch.decision == Some(HookDecision::Allow) {
        return Some(Continuation {
            is_continue: false,
            source: "hook".into(),
            reason: "Stop hook allowed stopping.".into(),
            input: None,
        });
    }
    None
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/bridge.rs"]
mod tests;
