//! 复用现有业务事件桥接声明式 hook：MCP 问询、配置否决、停止失败通知。
//! 这些挂点已由 owning crate 发布，hook-management 只做协议转换与消费。
use crate::hooks::HooksHandle;
use agent_runtime_contracts::execution_and_scheduling::r#loop::LoopOutcome;
use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, InputOrigin, LoopErrorReason, Prompt, StopReason, StopSignal,
};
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
use context_management_contracts::session::service::{SessionMetaTitleService, SessionService};
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use context_management_contracts::session::session_meta_title::TitleSource;
use context_management_contracts::session_management::compact::CompactTrigger;
use context_management_contracts::session_management::compact::PreCompactDecision;
use context_management_contracts::session_management::service::compact::{
    CompactPostCompactEvent, CompactPreCompactEvent,
};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use hook_management_contracts::{ExecuteCodeAgentHookRequest, HookDecision, HookOutcome};
use mcp_contracts::hooks::{
    ElicitationArgs, ElicitationDecision, ElicitationMode, ElicitationResultArgs,
    ElicitationResultWaterfall, ElicitationWaterfall,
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

/// Bridges run outside the tool request context, so read the session snapshot's
/// cwd instead of assuming the process was started in that workspace.
fn session_request(
    engine: &HooksHandle,
    hook_name: &str,
    session_id: String,
    input: serde_json::Value,
) -> ExecuteCodeAgentHookRequest {
    let mut req = request(hook_name, session_id.clone(), input);
    if let Some(cwd) = engine.0.session_cwd(&session_id) {
        req.cwd = cwd;
    }
    req
}

/// Claude matcher vocabulary for compact hooks is lowercase `manual`/`auto`.
/// Core's reactive compaction is an automatic, not user-requested, trigger.
fn compact_trigger_name(trigger: CompactTrigger) -> &'static str {
    match trigger {
        CompactTrigger::Manual => "manual",
        CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
    }
}

/// Loop reasons have no one-to-one Claude vocabulary; use the closest stable
/// failure type instead of exposing Rust Debug names in the hook envelope.
fn stop_failure_error(reason: LoopErrorReason) -> &'static str {
    match reason {
        LoopErrorReason::HandlerFailed | LoopErrorReason::InvalidRequest => "invalid_request",
        LoopErrorReason::ContextLimitExceeded | LoopErrorReason::Transient => "server_error",
        _ => "unknown",
    }
}

fn elicitation_mode_name(mode: Option<&ElicitationMode>) -> serde_json::Value {
    match mode {
        Some(ElicitationMode::Form) => json!("form"),
        Some(ElicitationMode::Url) => json!("url"),
        None => serde_json::Value::Null,
    }
}

fn elicitation_decision(
    batch: &hook_management_contracts::HookBatchResult,
) -> Option<ElicitationDecision> {
    if batch.decision == Some(HookDecision::Deny) {
        return Some(ElicitationDecision {
            action: ElicitationAction::Decline,
            content: None,
        });
    }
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
        if action == ElicitationAction::Decline {
            return Some(ElicitationDecision {
                action,
                content: None,
            });
        }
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
    let req = session_request(
        &engine,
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

/// UserPromptSubmit 的处理结果。
enum UserPromptOutcome {
    /// 放行，输入不变。
    Continue,
    /// Hook 阻断本次输入：输入留着，但本轮不再发起模型请求。
    Abort(String),
    /// Hook 改写了输入：本次 Run 用改写后的 Prompt 落库并请求模型。
    Rewrite(Prompt),
}

/// UserPromptSubmit 的公共处理：触发 Hook、记录追加上下文、写会话标题。
async fn run_user_prompt_submit(
    engine: &HooksHandle,
    gate: &super::session::SessionStartGate,
    titles: Option<&cordis_plugin_sdk::ServiceRef<SessionMetaTitleService>>,
    session_id: &str,
    prompt: String,
) -> UserPromptOutcome {
    // 首轮屏障：等待本会话 SessionStart/Setup 完成，再走 UserPromptSubmit。
    gate.wait(session_id, Duration::from_secs(10)).await;
    // 兜底：不经过 session-controller 的入口（-p/sidecar）在此跑 Setup(init)。
    if !gate.setup_done(session_id) {
        let cwd = std::env::current_dir().unwrap_or_default();
        let _batch = super::session::run_setup_hook(
            engine,
            session_id,
            &cwd,
            json!({ "workspace": cwd, "trigger": "init" }),
        )
        .await;
        gate.mark_setup_done(session_id);
    }
    let req = session_request(
        engine,
        "UserPromptSubmit",
        session_id.to_owned(),
        json!({ "prompt": prompt }),
    );
    let batch = super::event_result(engine, req).await;
    if batch.decision == Some(HookDecision::Deny) || !batch.blocking_errors.is_empty() {
        let reason = batch
            .blocking_errors
            .first()
            .cloned()
            .or_else(|| batch.results.iter().find_map(|r| r.reason.clone()))
            .unwrap_or_else(|| "UserPromptSubmit hook blocked the prompt.".into());
        return UserPromptOutcome::Abort(reason);
    }
    // 改写输入：hook 返回替换后的 Prompt。解析失败按不改写处理并记诊断，不阻断输入。
    if let Some(updated) = batch.results.iter().find_map(|r| r.updated_input.clone()) {
        match serde_json::from_value::<Prompt>(updated) {
            Ok(prompt) => return UserPromptOutcome::Rewrite(prompt),
            Err(error) => {
                agent_telemetry::event!(Warn, "hook.prompt_update_invalid");
                tracing::warn!("hook.prompt_update_invalid");
                let _ = error;
            }
        }
    }
    engine
        .0
        .hook_contexts
        .record(session_id, "UserPromptSubmit", &batch.additional_contexts);
    if let Some(title) = batch
        .results
        .iter()
        .find_map(|result| result.effects.session_title.clone())
        && let Some(titles) = titles
    {
        let title = title.clone();
        let session_id = context_management_contracts::SessionId::from(session_id.to_owned());
        let titles = titles.clone();
        let outcome = titles
            .call_async(move |titles, _| async move {
                titles
                    .api
                    .save_custom_title(&session_id, &title, TitleSource::User, None)
                    .await
            })
            .await;
        if !matches!(outcome, Ok(Ok(()))) {
            agent_telemetry::event!(Warn, "hook.session_title_save_failed");
            tracing::warn!("hook.session_title_save_failed");
        }
    }
    UserPromptOutcome::Continue
}

/// 读会话里最后一条用户消息的正文。
///
/// 内核受理 Run 时已把这次输入作为用户消息确认进会话，所以这里读得到输入正文；
/// 读不到时返回空串，Hook 收到的 `prompt` 字段为空而不是缺失。
async fn last_user_prompt(
    sessions: Option<&cordis_plugin_sdk::ServiceRef<SessionService>>,
    session_id: &str,
) -> String {
    let Some(sessions) = sessions else {
        return String::new();
    };
    let sid = context_management_contracts::SessionId::from(session_id.to_owned());
    let Ok(Ok(view)) = sessions
        .call_async(move |sessions, _| async move {
            sessions.api.get_session_messages(&sid, None)
        })
        .await
    else {
        return String::new();
    };
    view.messages
        .iter()
        .rev()
        .find(|message| matches!(message, Message::User(_)))
        .and_then(|message| {
            message.blocks().iter().find_map(|block| match block {
                MessageBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })
        .unwrap_or_default()
        .to_owned()
}

/// 读会话里最后一条 assistant 消息的纯文本，供 Stop / StopFailure 注入
/// `last_assistant_message`（3.x 语义：末尾找 assistant，text 块 `\n` 拼接后 trim）。
///
/// 读不到（服务缺席、会话关闭、没有 assistant 消息或只有工具调用）时返回 None，
/// Hook 收到的字段为 JSON null。
async fn last_assistant_message(
    sessions: Option<&cordis_plugin_sdk::ServiceRef<SessionService>>,
    session_id: &str,
) -> Option<String> {
    let sessions = sessions?;
    let sid = context_management_contracts::SessionId::from(session_id.to_owned());
    let view = sessions
        .call_async(move |sessions, _| async move {
            sessions.api.get_session_messages(&sid, None)
        })
        .await;
    let view = view.ok()?.ok()?;
    view.messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::Assistant(conversation) => {
                let text = conversation
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        MessageBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let trimmed = text.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        })
}
/// 同一个 Run 只触发一次 UserPromptSubmit。
///
/// 两个入口（`loop.prompt` 与 `loop.lifecycle` 的 BeforeLoopStart）可能同时收到同一次
/// 提交，按 Run 去重，避免 Hook 执行两遍。
fn claim_user_prompt_run(
    seen: &std::sync::Mutex<std::collections::HashSet<String>>,
    run_id: &str,
) -> bool {
    let Ok(mut seen) = seen.lock() else {
        return true;
    };
    // Run 数量随会话增长；超过上限就整体清空，代价只是极小概率重跑一次 Hook。
    if seen.len() > 1024 {
        seen.clear();
    }
    seen.insert(format!("prompt:{run_id}"))
}

pub(super) fn register(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    sessions: Option<cordis_plugin_sdk::ServiceRef<SessionService>>,
    registry: std::sync::Arc<super::watch::WatchRegistry>,
    gate: std::sync::Arc<super::session::SessionStartGate>,
    titles: Option<cordis_plugin_sdk::ServiceRef<SessionMetaTitleService>>,
) -> io::Result<()> {
    // PreCompact：compact 的 pre/compact waterfall。hook 否决 → Abort；纯文本 stdout →
    // custom_instructions_override（追加在用户指令之后）。
    let pre_engine = engine.clone();
    ctx.on(
        Listener::<CompactPreCompactEvent>::around(move |_, payload, next| {
            let engine = pre_engine.clone();
            Box::pin(async move {
                let session_id = payload.session_id.to_string();
                let req = session_request(
                    &engine,
                    "PreCompact",
                    session_id.clone(),
                    json!({
                        "trigger": compact_trigger_name(payload.trigger),
                        "custom_instructions": payload.custom_instructions,
                        "message_count": payload.messages.len(),
                    }),
                );
                let batch = super::event_result(&engine, req).await;
                engine.0.hook_contexts.record(
                    &session_id,
                    "PreCompact",
                    &batch.additional_contexts,
                );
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
                let req = session_request(
                    &engine,
                    "PostCompact",
                    payload.session_id.to_string(),
                    json!({
                        "trigger": compact_trigger_name(payload.trigger),
                        "message_count": payload.messages.len(),
                        "compact_summary": payload.candidate.raw_summary,
                    }),
                );
                let batch = super::event_result(&engine, req.clone()).await;
                if engine.0.deliver_notification(&req, batch).await.is_err() {
                    agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
                    tracing::warn!("hook.notification_delivery_failed");
                }
                next.run(payload).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // CwdChanged：session-meta-cwd 在 cd 完成后发射 session/cwd_change（notify），
    // 桥接为 CwdChanged hook；出参 watchPaths 同步 fs watch、additionalContext 注入。
    let cwd_engine = engine.clone();
    let cwd_registry = registry;
    ctx.on(Listener::<
        context_management_contracts::session::service::session_meta_cwd::SessionCwdChangeEvent,
    >::observer(move |_, envelope: EventEnvelope<SessionCwdChangePayload>| {
        let engine = cwd_engine.clone();
        let registry = cwd_registry.clone();
        async move {
            let session = envelope.session_id().to_string();
            let payload = envelope.properties;
            let mut req = request(
                "CwdChanged",
                session.clone(),
                json!({
                    "old_cwd": payload.previous_directory,
                    "new_cwd": payload.directory,
                    "reason": serde_json::Value::Null,
                }),
            );
            req.cwd = payload.directory.clone();
            // Bind the new cwd before running its hooks: the real cd path reaches
            // `event_result` directly, which does not auto-prepare session-scoped
            // settings (run() only auto-prepares when session_id is empty).
            if engine
                .0
                .prepare_settings(Some(&session), &payload.directory, false)
                .await
                .is_err()
            {
                agent_telemetry::event!(Warn, "hook.session_settings_preparation_failed");
                tracing::warn!("hook.session_settings_preparation_failed");
            }
            let batch = super::event_result(&engine, req.clone()).await;
            if engine
                .0
                .deliver_notification(&req, batch.clone())
                .await
                .is_err()
            {
                agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
                tracing::warn!("hook.notification_delivery_failed");
            }
            engine
                .0
                .hook_contexts
                .record(&session, "CwdChanged", &batch.additional_contexts);
            let paths: Vec<String> = batch
                .results
                .iter()
                .filter_map(|r| r.effects.watch_paths.clone())
                .flatten()
                .collect();
            let cwd = payload.directory.clone();
            let mut wanted = engine.0.file_changed_static_paths(&session, &cwd);
            wanted.extend(paths);
            registry.sync(&session, &wanted).await;
            Ok(())
        }
    })
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    // SubagentStart/Stop：loop.lifecycle 载荷带 agent_context（含 parent_agent_id），
    // 过滤子代理后在 BeforeLoopStart / BeforeLoopEnd 触发。
    let subagent = engine.clone();
    ctx.on(
        Listener::<LoopLifecycleWaterfall>::around(move |_, hook, next| {
            let engine = subagent.clone();
            Box::pin(async move {
                if hook.stage == LoopLifecycleStage::BeforeLoopStart {
                    engine.0.pending_stops.clear(&hook.session_id.to_string());
                }
                let agent = &hook.payload.agent_context;
                if agent.parent_agent_id.is_some() {
                    let (name, extra) = match hook.stage {
                        LoopLifecycleStage::BeforeLoopStart => ("SubagentStart", json!({})),
                        LoopLifecycleStage::BeforeLoopEnd => {
                            // 本轮模型输出就是子代理的最终回复；空串按 3.x 语义给 null。
                            let model_response = &hook.payload.turn.model_response;
                            let last_message = (!model_response.trim().is_empty())
                                .then(|| model_response.trim().to_owned());
                            (
                                "SubagentStop",
                                json!({
                                    "stop_hook_active": false,
                                    "last_assistant_message": last_message,
                                }),
                            )
                        }
                        _ => return next.run(hook).await,
                    };
                    let mut input = json!({
                        "agent_id": agent.agent_id.to_string(),
                        "agent_type": agent.agent_type,
                        "parent_agent_id": agent.parent_agent_id.as_ref().map(|p| p.to_string()),
                    });
                    super::session::inject_subagent_identity(&mut input, true);
                    if let (Some(obj), Some(extra_obj)) = (input.as_object_mut(), extra.as_object())
                    {
                        for (k, v) in extra_obj {
                            obj.insert(k.clone(), v.clone());
                        }
                    }
                    // 子代理的会话 ID 就是其 agent_id 的值（`SessionId::from(agent_id)`，
                    // 见 agent-coordination 的子代理派发），据此拿子代理自己的 transcript。
                    if name == "SubagentStop" {
                        let sub_session =
                            context_management_contracts::SessionId::from(agent.agent_id.as_str());
                        if let Some(path) = engine.0.transcript_path(sub_session.as_str()).await {
                            input["agent_transcript_path"] = json!(path.clone());
                            input["transcript"] = json!(path);
                        }
                    }
                    let session = hook.session_id.to_string();
                    let req = session_request(&engine, name, session.clone(), input);
                    let batch = super::event_result(&engine, req).await;
                    engine
                        .0
                        .hook_contexts
                        .record(&session, name, &batch.additional_contexts);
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
                let req = session_request(
                    &engine,
                    "Elicitation",
                    args.session_id.to_string(),
                    json!({
                        "mcp_server_name": args.mcp_server_name,
                        "elicitation_id": args.elicitation_id,
                        "message": args.message,
                        "url": args.url,
                        "requested_schema": args.requested_schema,
                        "mode": elicitation_mode_name(args.mode.as_ref()),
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
                let req = session_request(
                    &engine,
                    "ElicitationResult",
                    session.clone(),
                    json!({
                        "mcp_server_name": server,
                        "elicitation_id": args.elicitation_id,
                        "action": action,
                        "content": args.content,
                        "mode": elicitation_mode_name(args.mode.as_ref()),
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
                    agent_telemetry::event!(Warn, "hook.settings_refresh_failed");
                    tracing::warn!("hook.settings_refresh_failed");
                }
                let mut batch = super::event_result(&engine, request.clone()).await;
                sanitize_policy_config_change(&mut batch, &request);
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
    let stop_failure_sessions = sessions.clone();
    ctx.on(
        Listener::<AgentCompletedEvent>::observer(move |_, envelope| {
            let engine = stop_failure.clone();
            let sessions = stop_failure_sessions.clone();
            async move {
                let payload = &envelope.properties;
                if payload.outcome != LoopOutcome::Failed {
                    return Ok(());
                }
                let session_id = payload.identity.session_id.to_string();
                let last_message =
                    last_assistant_message(sessions.as_ref(), &session_id).await;
                let req = session_request(
                    &engine,
                    "StopFailure",
                    session_id,
                    if let Some(error) = payload.errors.first() {
                        json!({
                            "error": stop_failure_error(error.reason),
                            "error_details": error.message,
                            "last_assistant_message": last_message,
                        })
                    } else {
                        json!({ "error": "unknown", "last_assistant_message": last_message })
                    },
                );
                let _batch = super::event_result(&engine, req).await;
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // continue:false（stop_loop）在轮次结束后消费：工具结果已落盘，
    // 通过 LoopPayload.stop_signal 让 Agent Runtime 登记停止原因并停止后续轮次。
    let stop_request = engine.clone();
    ctx.on(
        Listener::<LoopLifecycleWaterfall>::around(move |_, mut hook, next| {
            let engine = stop_request.clone();
            Box::pin(async move {
                if hook.stage == LoopLifecycleStage::AfterTurnEnd {
                    if let Some(stop) = engine.0.pending_stops.take(&hook.session_id.to_string()) {
                        if hook.payload.stop_signal.is_none() {
                            hook.payload.stop_signal = Some(StopSignal {
                                stop_reason: StopReason::Requested(stop.reason),
                                source: "hook".into(),
                            });
                        }
                    }
                }
                next.run(hook).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // Stop：续推 waterfall 派发即表示「模型给出最终答复、准备收工」，所以 Stop hook
    // 在这里执行，hook 说继续就由续推机制再开一轮。
    //
    // 内核只在正常停止时派发续推（出错直接进终态），`error` 恒为空；保留这个判断是
    // 防御性的：万一内核以后在出错轮次也派发，这里仍按旧语义把出错轮次交给重试决策。
    let stop = engine.clone();
    let stop_sessions = sessions.clone();
    ctx.on(Listener::<LoopContinuationWaterfall>::around(
        move |_, input: LoopContinuationInput, next| {
            let engine = stop.clone();
            let sessions = stop_sessions.clone();
            Box::pin(async move {
                if input.error.is_some() {
                    return next.run(input).await;
                }
                let last_message =
                    last_assistant_message(sessions.as_ref(), input.session_id.as_str()).await;
                let req = session_request(
                    &engine,
                    "Stop",
                    input.session_id.to_string(),
                    json!({
                        "stop_hook_active": engine.0.stop_hook_active(input.session_id.as_str()),
                        "turn_count": input.turn_count,
                        "tool_call_count": input.tool_call_count,
                        "last_assistant_message": last_message,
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

    // UserPromptSubmit 有两个入口，按 Run 去重，只执行一次：
    //
    // 1. `loop.prompt`（LoopPromptWaterfall）：契约上的正确位置——「用户输入写入会话前的
    //    明确改写入口」，输入落库前完成改写或拒绝。
    // 2. `loop.lifecycle` 的 BeforeLoopStart：兜底入口，覆盖没有经过 `loop.prompt` 的
    //    恢复场景；此时输入已落库，只能阻断本轮，不能改写。
    //
    // 输入正文：内核受理 Run 时已把这次输入作为用户消息确认进会话，所以从会话消息读。
    let ups_seen: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::Arc::default();
    let ups_engine = engine.clone();
    let ups_gate = gate.clone();
    let ups_titles = titles.clone();
    let ups_seen_prompt = ups_seen.clone();
    ctx.on(
        Listener::<LoopPromptWaterfall>::around(move |_, input: LoopPromptArgs, next| {
            let engine = ups_engine.clone();
            let gate = ups_gate.clone();
            let titles = ups_titles.clone();
            let seen = ups_seen_prompt.clone();
            Box::pin(async move {
                if !matches!(input.origin, InputOrigin::User) {
                    return next.run(input).await;
                }
                if !claim_user_prompt_run(&seen, input.run_id.as_str()) {
                    return next.run(input).await;
                }
                let reason = run_user_prompt_submit(
                    &engine,
                    &gate,
                    titles.as_ref(),
                    input.session_id.as_str(),
                    input.prompt.text.clone(),
                )
                .await;
                match reason {
                    UserPromptOutcome::Abort(reason) => Ok(LoopPromptOutput::Abort {
                        reason: Some(reason),
                    }),
                    // 改写后的 Prompt 由内核写进会话并作为本次 Run 的最终输入。
                    UserPromptOutcome::Rewrite(prompt) => Ok(LoopPromptOutput::Continue { prompt }),
                    UserPromptOutcome::Continue => next.run(input).await,
                }
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    // `loop.lifecycle` 的 BeforeLoopStart：主线程 Run 的 UserPromptSubmit 入口。
    // 子代理的 Run 不触发（旧 CodeAgent 的 UserPromptSubmit 只面向主线程的用户输入）。
    let ups_lifecycle_engine = engine.clone();
    let ups_lifecycle_gate = gate.clone();
    let ups_lifecycle_titles = titles;
    let ups_lifecycle_sessions = sessions;
    let ups_lifecycle_seen = ups_seen;
    ctx.on(
        Listener::<LoopLifecycleWaterfall>::around(move |_, mut hook, next| {
            let engine = ups_lifecycle_engine.clone();
            let gate = ups_lifecycle_gate.clone();
            let titles = ups_lifecycle_titles.clone();
            let sessions = ups_lifecycle_sessions.clone();
            let seen = ups_lifecycle_seen.clone();
            Box::pin(async move {
                if hook.stage != LoopLifecycleStage::BeforeLoopStart
                    || hook.payload.agent_context.parent_agent_id.is_some()
                {
                    return next.run(hook).await;
                }
                if !claim_user_prompt_run(&seen, hook.run_id.as_str()) {
                    return next.run(hook).await;
                }
                let session = hook.session_id.as_str().to_owned();
                let prompt = last_user_prompt(sessions.as_ref(), &session).await;
                let reason = run_user_prompt_submit(
                    &engine,
                    &gate,
                    titles.as_ref(),
                    &session,
                    prompt,
                )
                .await;
                match reason {
                    UserPromptOutcome::Abort(reason) => {
                        // 阻断：输入已落会话，但本轮不再发起模型请求。
                        hook.payload.stop_signal = Some(StopSignal {
                            stop_reason: StopReason::Requested(reason),
                            source: "UserPromptSubmit hook".to_owned(),
                        });
                    }
                    // 改写只能在输入准入阶段生效；本路径已过该阶段，无法换输入。
                    UserPromptOutcome::Rewrite(_) => {
                        agent_telemetry::event!(Warn, "hook.prompt_update_too_late");
                        tracing::warn!("hook.prompt_update_too_late");
                    }
                    UserPromptOutcome::Continue => {}
                }
                next.run(hook).await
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
                let req = session_request(
                    &engine,
                    "MessageDisplay",
                    input.session_id.to_string(),
                    json!({
                        "delta": input.delta,
                        "final": input.final_batch,
                        "turn_id": input.turn_id.to_string(),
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

/// Claude semantics: policy settings are enterprise-managed. ConfigChange still
/// runs for audit, but a policy-source veto can never block the reload.
fn sanitize_policy_config_change(
    batch: &mut hook_management_contracts::HookBatchResult,
    request: &ExecuteCodeAgentHookRequest,
) {
    if request.input["source"] == json!("policy_settings") {
        batch.outcome = HookOutcome::Success;
        batch.decision = None;
        batch.blocking_errors.clear();
    }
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
