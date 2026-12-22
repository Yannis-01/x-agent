use crate::hooks::HooksHandle;
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeTarget, ConfigChanged, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::ConfigSource;
use context_management_contracts::session::service::session_meta_cwd::SessionCwdChangeEvent;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionMetaTitleService, SessionService,
    SessionStateRestoredEvent,
};
use context_management_contracts::session::session::ParentType;
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::session::session_meta_title::TitleSource;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, SessionClosedPayload,
    SessionCreatedPayload, SessionStateRestoredPayload,
};
use context_management_contracts::session_management::compact::SessionCompacted;
use context_management_contracts::session_management::service::compact::SessionCompactedEvent;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use hook_management_contracts::{
    CodeAgentHooks, ExecuteCodeAgentHookRequest, services::SessionReload,
};
use serde_json::{Value, json};
use session_controller_contracts::{SessionReadyInput, SessionReadyWaterfall};
use std::time::Duration;
use std::{io, path::Path};

/// 会话首轮屏障：SessionStart/Setup 在会话生命周期事件里异步执行，loop.prompt 在首轮
/// 输入落库前等待其完成，保证 additionalContext 先于首轮模型请求可见。
#[derive(Default)]
pub(super) struct SessionStartGate {
    pending:
        std::sync::Mutex<std::collections::HashMap<String, tokio::sync::watch::Receiver<bool>>>,
    setup_done: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// 3.x compatible sub-agent identity fields.
///
/// `session_type` only distinguishes the two shapes scripts care about:
/// `task` for sub-agent sessions and `main` for ordinary sessions.
pub(crate) fn inject_subagent_identity(input: &mut Value, is_subagent: bool) {
    input["is_subagent"] = json!(is_subagent);
    input["session_type"] = json!(if is_subagent { "task" } else { "main" });
}

/// Determine whether a session is a sub-agent session from the durable
/// parent relationship rather than guessing from agent/session identifiers.
pub(crate) async fn session_is_subagent(
    sessions: Option<&cordis_plugin_sdk::ServiceRef<SessionService>>,
    session_id: &str,
) -> bool {
    let Some(sessions) = sessions else {
        return false;
    };
    let sid = context_management_contracts::SessionId::from(session_id.to_owned());
    let Ok(Ok(response)) = sessions
        .call_async(move |service, _| async move { service.api.get_session(&sid).await })
        .await
    else {
        return false;
    };
    response.info.parent_type == Some(ParentType::Parent)
}

impl SessionStartGate {
    /// 登记一次会话启动/恢复/压缩的 SessionStart 执行，返回完成信号。
    pub(super) fn begin(&self, session: &str) -> tokio::sync::watch::Sender<bool> {
        let (tx, rx) = tokio::sync::watch::channel(false);
        self.pending.lock().unwrap().insert(session.to_owned(), rx);
        tx
    }

    /// Setup 每会话只跑一次：session.ready 与 loop.prompt 兜底共用该标记。
    pub(super) fn mark_setup_done(&self, session: &str) {
        self.setup_done.lock().unwrap().insert(session.to_owned());
    }

    pub(super) fn setup_done(&self, session: &str) -> bool {
        self.setup_done.lock().unwrap().contains(session)
    }

    pub(super) fn forget(&self, session: &str) {
        self.setup_done.lock().unwrap().remove(session);
        self.pending.lock().unwrap().remove(session);
    }

    /// 首轮输入等待 SessionStart 完成；无登记或超时则直接放行，不阻塞主链。
    pub(super) async fn wait(&self, session: &str, budget: Duration) {
        let Some(mut rx) = self.pending.lock().unwrap().remove(session) else {
            return;
        };
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            if *rx.borrow_and_update() {
                return;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, rx.changed()).await.is_err() {
                agent_telemetry::event!(Warn, "hook.session_start_barrier_timeout");
                tracing::warn!("hook.session_start_barrier_timeout");
                return;
            }
        }
    }
}

pub(super) fn register(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    registry: std::sync::Arc<super::watch::WatchRegistry>,
    gate: std::sync::Arc<SessionStartGate>,
) -> io::Result<()> {
    let titles = ctx.get::<SessionMetaTitleService>().ok();
    // 缓存会话当前工作目录，供 SessionCompacted 的 SessionStart 等无法回读会话的场景使用；
    // 创建、恢复与 cwd_change 都更新缓存，确保 `cd` / worktree 切换后不是创建目录。
    let cwd_cache: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<String, std::path::PathBuf>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let subagent_cache: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, bool>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    // SessionStart 的 additionalContext 经会话消息端口注入（context reminder），
    // 供首轮请求组装消费；hook 在设置准备完成后触发一次。
    let sessions = ctx.get::<SessionService>().ok();
    let created = engine.clone();
    let created_sessions = sessions.clone();
    let created_titles = titles.clone();
    let created_registry = registry.clone();
    let created_cwd_cache = cwd_cache.clone();
    let created_subagent_cache = subagent_cache.clone();
    let created_gate = gate.clone();
    ctx.on(Listener::<SessionCreatedEvent>::observer(
        move |_, envelope: EventEnvelope<SessionCreatedPayload>| {
            let engine = created.clone();
            let sessions = created_sessions.clone();
            let titles = created_titles.clone();
            let registry = created_registry.clone();
            let cwd_cache = created_cwd_cache.clone();
            let subagent_cache = created_subagent_cache.clone();
            let gate = created_gate.clone();
            async move {
                let session_id = envelope.session_id();
                let payload = envelope.properties;
                cwd_cache
                    .lock()
                    .unwrap()
                    .insert(session_id.as_str().to_owned(), payload.cwd.clone());
                let done = gate.begin(session_id.as_str());
                prepare(&engine, session_id.as_str(), &payload.cwd).await;
                emit_session_start(
                    &engine,
                    session_id.as_str(),
                    &payload.cwd,
                    "startup",
                    sessions.as_ref(),
                    titles.as_ref(),
                    &registry,
                    &subagent_cache,
                )
                .await;
                let _ = done.send(true);
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    // 会话当前工作目录切换（`cd` 与 worktree 临时切换）同步刷新缓存。
    let moved_cwd_cache = cwd_cache.clone();
    ctx.on(Listener::<SessionCwdChangeEvent>::observer(
        move |_, envelope: EventEnvelope<SessionCwdChangePayload>| {
            let cwd_cache = moved_cwd_cache.clone();
            async move {
                cwd_cache.lock().unwrap().insert(
                    envelope.session_id().as_str().to_owned(),
                    envelope.properties.directory,
                );
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    if let Ok(sessions) = ctx.get::<SessionService>() {
        let restored = engine.clone();
        let restored_titles = titles.clone();
        let restored_registry = registry.clone();
        let restored_cwd_cache = cwd_cache.clone();
        let restored_subagent_cache = subagent_cache.clone();
        let restored_gate = gate.clone();
        ctx.on(Listener::<SessionStateRestoredEvent>::observer(
            move |_, envelope: EventEnvelope<SessionStateRestoredPayload>| {
                let engine = restored.clone();
                let sessions = sessions.clone();
                let titles = restored_titles.clone();
                let registry = restored_registry.clone();
                let cwd_cache = restored_cwd_cache.clone();
                let subagent_cache = restored_subagent_cache.clone();
                let gate = restored_gate.clone();
                async move {
                    let session_id = envelope.session_id();
                    if let Ok(Ok(cwd)) =
                        sessions.call(|service, _| service.api.get_cwd(&session_id))
                    {
                        cwd_cache
                            .lock()
                            .unwrap()
                            .insert(session_id.as_str().to_owned(), cwd.clone());
                        let done = gate.begin(session_id.as_str());
                        prepare(&engine, session_id.as_str(), &cwd).await;
                        gate.mark_setup_done(session_id.as_str());
                        emit_session_start(
                            &engine,
                            session_id.as_str(),
                            &cwd,
                            "resume",
                            Some(&sessions),
                            titles.as_ref(),
                            &registry,
                            &subagent_cache,
                        )
                        .await;
                        let _ = done.send(true);
                    }
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))
            .map_err(io::Error::other)?;
    }

    // SessionStart(source=compact)：压缩收尾后重新注入启动上下文；同样登记首轮屏障。
    let compacted = engine.clone();
    let compacted_sessions = sessions.clone();
    let compacted_titles = titles.clone();
    let compacted_registry = registry.clone();
    let compacted_gate = gate.clone();
    let compacted_cwd_cache = cwd_cache.clone();
    let compacted_subagent_cache = subagent_cache.clone();
    ctx.on(Listener::<SessionCompactedEvent>::observer(
        move |_, envelope: EventEnvelope<SessionCompacted>| {
            let engine = compacted.clone();
            let sessions = compacted_sessions.clone();
            let titles = compacted_titles.clone();
            let registry = compacted_registry.clone();
            let gate = compacted_gate.clone();
            let cwd_cache = compacted_cwd_cache.clone();
            let subagent_cache = compacted_subagent_cache.clone();
            async move {
                let session_id = envelope.session_id();
                let session = session_id.to_string();
                let cwd = cwd_cache
                    .lock()
                    .unwrap()
                    .get(&session)
                    .cloned()
                    .or_else(|| {
                        sessions.as_ref().and_then(|sessions| {
                            sessions
                                .call(|service, _| service.api.get_cwd(&session_id))
                                .ok()
                                .and_then(|result| result.ok())
                        })
                    })
                    .unwrap_or_default();
                let done = gate.begin(&session);
                prepare(&engine, &session, &cwd).await;
                gate.mark_setup_done(&session);
                emit_session_start(
                    &engine,
                    &session,
                    &cwd,
                    "compact",
                    sessions.as_ref(),
                    titles.as_ref(),
                    &registry,
                    &subagent_cache,
                )
                .await;
                let _ = done.send(true);
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    // SessionEnd：关闭前通知型 hook；cwd/reason 优先取事件载荷（master 已补），缓存兜底。
    let end_engine = engine.clone();
    let end_cwd_cache = cwd_cache.clone();
    let end_subagent_cache = subagent_cache.clone();
    let end_gate = gate.clone();
    ctx.on(Listener::<SessionClosedEvent>::observer(
        move |_, envelope: EventEnvelope<SessionClosedPayload>| {
            let engine = end_engine.clone();
            let cwd_cache = end_cwd_cache.clone();
            let subagent_cache = end_subagent_cache.clone();
            let end_gate = end_gate.clone();
            async move {
                let session_id = envelope.session_id();
                let payload = envelope.properties;
                let cached = cwd_cache.lock().unwrap().remove(session_id.as_str());
                let cwd = payload.cwd.clone().or(cached).unwrap_or_default();
                let is_subagent = subagent_cache
                    .lock()
                    .unwrap()
                    .get(session_id.as_str())
                    .copied()
                    .unwrap_or(false);
                let mut input = json!({ "reason": payload.reason.as_str() });
                inject_subagent_identity(&mut input, is_subagent);
                let request = ExecuteCodeAgentHookRequest {
                    invocation_id: None,
                    recheck: None,
                    hook_name: "SessionEnd".into(),
                    cwd,
                    session_id: session_id.to_string(),
                    input,
                    managed: false,
                    decision_only: false,
                    budget: Duration::from_millis(1500),
                    non_interactive: true,
                };
                let _batch = super::event_result(&engine, request).await;
                engine.end_session(session_id.as_str()).ok();
                end_gate.forget(session_id.as_str());
                engine.0.hook_contexts.clear(session_id.as_str());
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    let changed = engine.clone();
    ctx.on(Listener::<ConfigChanged>::observer(move |_, change| {
        let engine = changed.clone();
        async move {
            engine.0.refresh_settings(&change).await;
            Ok(())
        }
    })
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    // SessionReload：强制刷新单个会话的设置快照。
    //
    // 与 ConfigChanged 的自动同步不同，这里**不检查 frozen**：会话级 hook 配置在会话开始时
    // 冻结（`store.rs` 的 `settings_frozen`），后续全局设置变更不再影响它；只有显式的
    // reload 才能让被冻结的会话重新读取配置。当前没有生产派发方，能力已就绪、待接线
    // （候选：`/reload` 斜杠命令、HTTP `server.reload` 的会话级变体）。
    let reload = engine.clone();
    ctx.on(Listener::<SessionReload>::sync(move |_, session_id| {
        reload.0.reload_session_settings(&session_id);
        Ok(())
    })
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

/// Setup(init) 执行入口：session.ready 与 loop.prompt 兜底共用，保证每会话一次。
pub(super) async fn run_setup_hook(
    engine: &HooksHandle,
    session: &str,
    cwd: &Path,
    input: serde_json::Value,
) -> hook_management_contracts::HookBatchResult {
    super::event_result(
        engine,
        ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: "Setup".into(),
            cwd: cwd.to_path_buf(),
            session_id: session.to_owned(),
            input,
            managed: false,
            decision_only: false,
            budget: Duration::from_secs(10),
            non_interactive: true,
        },
    )
    .await
}

/// session.ready 准备屏障：session-controller 转交 Runtime 前派发；
/// hook-management 在此执行 Setup(init)。Setup 不能否决会话准备；
/// 决策、阻断错误和上下文出参只用于审计/诊断。
pub(super) fn register_session_ready(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    gate: std::sync::Arc<SessionStartGate>,
) -> io::Result<()> {
    let ready_engine = engine.clone();
    let ready_gate = gate;
    ctx.on(
        Listener::<SessionReadyWaterfall>::around(move |_, input: SessionReadyInput, next| {
            let engine = ready_engine.clone();
            let gate = ready_gate.clone();
            Box::pin(async move {
                let Some(session_id) = input.session_id.as_ref() else {
                    return next.run(input).await;
                };
                let session = session_id.to_string();
                if !gate.setup_done(&session) {
                    let batch = run_setup_hook(
                        &engine,
                        &session,
                        &input.cwd,
                        json!({ "workspace": input.cwd, "trigger": "init" }),
                    )
                    .await;
                    gate.mark_setup_done(&session);
                    if batch.decision.is_some() || !batch.blocking_errors.is_empty() {
                        agent_telemetry::event!(Warn, "hook.setup_decision_ignored");
                        tracing::warn!("hook.setup_decision_ignored");
                    }
                }
                next.run(input).await
            })
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/session_start_gate.rs"]
mod session_start_gate_tests;

/// Maps the configuration layer to the 3.x `ConfigChange.source` vocabulary.
/// Global store polling and plugin defaults have no ConfigChange source and do not fire the hook.
pub(super) fn config_change_request(change: SettingsChange) -> Option<ExecuteCodeAgentHookRequest> {
    let source = match change.target {
        ChangeTarget::SettingsLayer(ConfigSource::User | ConfigSource::UserLocal) => {
            "user_settings"
        }
        ChangeTarget::SettingsLayer(ConfigSource::Additional) => "additional_settings",
        ChangeTarget::SettingsLayer(ConfigSource::Project) => "project_settings",
        ChangeTarget::SettingsLayer(ConfigSource::Local) => "local_settings",
        ChangeTarget::SettingsLayer(ConfigSource::Flag) => "policy_settings",
        ChangeTarget::SettingsLayer(ConfigSource::Plugin) | ChangeTarget::GlobalStore => {
            return None;
        }
    };
    Some(ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: "ConfigChange".into(),
        cwd: change
            .project_root
            .or_else(|| std::env::current_dir().ok())?,
        session_id: String::new(),
        input: json!({"source": source, "file_path": change.path.to_string_lossy()}),
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(10),
        non_interactive: true,
    })
}

async fn prepare(engine: &HooksHandle, session_id: &str, cwd: &Path) {
    if engine
        .0
        .prepare_settings(Some(session_id), cwd, false)
        .await
        .is_err()
    {
        agent_telemetry::event!(Warn, "hook.session_settings_preparation_failed");
        tracing::warn!("hook.session_settings_preparation_failed");
    }
}

/// Fires the SessionStart hook for one session lifecycle start. `source`
/// follows the 3.x vocabulary: `startup` for fresh sessions, `resume` for
/// restored ones.
async fn emit_session_start(
    engine: &HooksHandle,
    session_id: &str,
    cwd: &Path,
    source: &str,
    sessions: Option<&cordis_plugin_sdk::ServiceRef<SessionService>>,
    titles: Option<&cordis_plugin_sdk::ServiceRef<SessionMetaTitleService>>,
    registry: &std::sync::Arc<super::watch::WatchRegistry>,
    subagent_cache: &std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, bool>>>,
) {
    let is_subagent = session_is_subagent(sessions, session_id).await;
    subagent_cache
        .lock()
        .unwrap()
        .insert(session_id.to_owned(), is_subagent);
    let mut input = json!({"source": source});
    inject_subagent_identity(&mut input, is_subagent);
    let request = ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: "SessionStart".into(),
        cwd: cwd.to_path_buf(),
        session_id: session_id.to_owned(),
        input,
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(10),
        non_interactive: true,
    };
    let batch = super::event_result(engine, request.clone()).await;
    if engine
        .0
        .deliver_notification(&request, batch.clone())
        .await
        .is_err()
    {
        agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
        tracing::warn!("hook.notification_delivery_failed");
    }
    engine
        .0
        .hook_contexts
        .record(session_id, "SessionStart", &batch.additional_contexts);
    if source == "startup"
        && let Some(initial) = batch
            .results
            .iter()
            .find_map(|result| result.effects.initial_user_message.clone())
    {
        emit_initial_user_message(sessions, session_id, &initial).await;
    }
    if batch
        .results
        .iter()
        .any(|result| result.effects.reload_skills == Some(true))
        && engine.0.reload_extensions(cwd).await.is_err()
    {
        agent_telemetry::event!(Warn, "hook.reload_skills_failed");
        tracing::warn!("hook.reload_skills_failed");
    }
    if matches!(source, "startup" | "resume" | "fork")
        && let Some(title) = batch
            .results
            .iter()
            .find_map(|result| result.effects.session_title.clone())
        && let Some(titles) = titles
    {
        let title = title.clone();
        let session_id = context_management_contracts::SessionId::from(session_id.to_owned());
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
    let paths: Vec<String> = batch
        .results
        .iter()
        .filter_map(|r| r.effects.watch_paths.clone())
        .flatten()
        .collect();
    // watch 集合 = 静态 FileChanged matcher 路径 + 动态 watchPaths（对齐 3.x）。
    let mut wanted = engine.0.file_changed_static_paths(session_id, cwd);
    wanted.extend(paths);
    registry.sync(session_id, &wanted).await;
}

/// `initialUserMessage` is the first user turn, not an auxiliary system
/// reminder. It only applies to new startup sessions in non-interactive/SDK
/// flows; a later user prompt follows it naturally.
async fn emit_initial_user_message(
    sessions: Option<&cordis_plugin_sdk::ServiceRef<SessionService>>,
    session_id: &str,
    text: &str,
) {
    let Some(sessions) = sessions else {
        return;
    };
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head.is_mute = false;
    let message = Message::User(body);
    let session_id = context_management_contracts::SessionId::from(session_id.to_owned());
    if sessions
        .call_async(move |sessions, _| async move {
            sessions
                .api
                .append_message(&session_id, message, None)
                .await
        })
        .await
        .is_err()
    {
        agent_telemetry::event!(Warn, "hook.initial_user_message_append_failed");
        tracing::warn!("hook.initial_user_message_append_failed");
    }
}
