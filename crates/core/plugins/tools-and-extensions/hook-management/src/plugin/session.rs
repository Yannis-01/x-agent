use crate::hooks::HooksHandle;
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, ConfigChanged, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::ConfigSource;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionService, SessionStateRestoredEvent,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use hook_management_contracts::{
    CodeAgentHooks, ExecuteCodeAgentHookRequest, services::SessionReload,
};
use serde_json::json;
use std::time::Duration;
use std::{io, path::Path};

pub(super) fn register(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    registry: std::sync::Arc<super::watch::WatchRegistry>,
) -> io::Result<()> {
    // SessionClosedEvent 在注册表移除后发射且载荷仅 session_id（cwd/reason 待 owning 补），
    // 故在此缓存会话 cwd，供 SessionEnd 使用。
    let cwd_cache: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, std::path::PathBuf>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    // SessionStart 的 additionalContext 经会话消息端口注入（context reminder），
    // 供首轮请求组装消费；hook 在设置准备完成后触发一次。
    let sessions = ctx.get::<SessionService>().ok();
    let created = engine.clone();
    let created_sessions = sessions.clone();
    let created_registry = registry.clone();
    let created_cwd_cache = cwd_cache.clone();
    ctx.on(
        Listener::<SessionCreatedEvent>::observer(move |_, payload| {
            let engine = created.clone();
            let sessions = created_sessions.clone();
            let registry = created_registry.clone();
            let cwd_cache = created_cwd_cache.clone();
            async move {
                cwd_cache
                    .lock()
                    .unwrap()
                    .insert(payload.session_id.as_str().to_owned(), payload.cwd.clone());
                prepare(&engine, payload.session_id.as_str(), &payload.cwd).await;
                // Setup 桥接：3.x 在 session-start lifecycle 触发（trigger=init）。
                let setup = ExecuteCodeAgentHookRequest {
                    invocation_id: None,
                    recheck: None,
                    hook_name: "Setup".into(),
                    cwd: payload.cwd.clone(),
                    session_id: payload.session_id.as_str().to_owned(),
                    input: json!({ "workspace": payload.cwd, "trigger": "init" }),
                    managed: false,
                    decision_only: false,
                    budget: Duration::from_secs(10),
                    non_interactive: true,
                };
                let setup_batch = super::event_result(&engine, setup).await;
                if setup_batch
                    .results
                    .iter()
                    .any(|r| r.env_delta.is_some())
                {
                    tracing::warn!("hook.env_delta_no_carrier");
                }
                emit_session_start(
                    &engine,
                    payload.session_id.as_str(),
                    &payload.cwd,
                    "startup",
                    sessions.as_ref(),
                    &registry,
                )
                .await;
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    if let Ok(sessions) = ctx.get::<SessionService>() {
        let restored = engine.clone();
        let restored_registry = registry.clone();
        let restored_cwd_cache = cwd_cache.clone();
        ctx.on(
            Listener::<SessionStateRestoredEvent>::observer(move |_, payload| {
                let engine = restored.clone();
                let sessions = sessions.clone();
                let registry = restored_registry.clone();
                let cwd_cache = restored_cwd_cache.clone();
                async move {
                    if let Ok(Ok(cwd)) =
                        sessions.call(|service, _| service.api.get_cwd(&payload.session_id))
                    {
                        cwd_cache
                            .lock()
                            .unwrap()
                            .insert(payload.session_id.as_str().to_owned(), cwd.clone());
                        prepare(&engine, payload.session_id.as_str(), &cwd).await;
                        emit_session_start(
                            &engine,
                            payload.session_id.as_str(),
                            &cwd,
                            "resume",
                            Some(&sessions),
                            &registry,
                        )
                        .await;
                    }
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    }

    // STUB(SessionEnd needs cwd and a close reason before dispose. session.closed
    // contains only the session ID, so it drives settings cleanup.)
    let closed = engine.clone();
    ctx.on(Listener::<SessionClosedEvent>::sync(move |_, payload| {
        let _ = closed.end_session(payload.session_id.as_str());
        Ok(())
    })
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    // SessionEnd：关闭前通知型 hook；cwd 经会话服务读取（dispose 前仍可读）。
    let end_engine = engine.clone();
    let end_sessions = sessions.clone();
    let end_cwd_cache = cwd_cache.clone();
    ctx.on(
        Listener::<SessionClosedEvent>::observer(move |_, payload| {
            let engine = end_engine.clone();
            let sessions = end_sessions.clone();
            let cwd_cache = end_cwd_cache.clone();
            async move {
                let cwd = cwd_cache
                    .lock()
                    .unwrap()
                    .remove(payload.session_id.as_str())
                    .unwrap_or_default();
                let request = ExecuteCodeAgentHookRequest {
                    invocation_id: None,
                    recheck: None,
                    hook_name: "SessionEnd".into(),
                    cwd,
                    session_id: payload.session_id.as_str().to_owned(),
                    input: json!({ "reason": serde_json::Value::Null }),
                    managed: false,
                    decision_only: false,
                    budget: Duration::from_millis(1500),
                    non_interactive: true,
                };
                let _batch = super::event_result(&engine, request).await;
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;

    let reload = engine.clone();
    ctx.on(Listener::<SessionReload>::sync(move |_, session_id| {
        reload.0.reload_session_settings(&session_id);
        Ok(())
    })
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    let changed = engine.clone();
    ctx.on(Listener::<ConfigChanged>::observer(move |_, change| {
        let engine = changed.clone();
        async move {
            engine.0.refresh_settings(&change).await;
            // External changes already ran ConfigChange during ReviewSettingsChange.
            if change.origin == ChangeOrigin::InternalWrite
                && let Some(request) = config_change_request(change)
            {
                super::event_result(&engine, request).await;
            }
            Ok(())
        }
    })
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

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
    registry: &std::sync::Arc<super::watch::WatchRegistry>,
) {
    let batch = super::event_result(
        engine,
        ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: "SessionStart".into(),
            cwd: cwd.to_path_buf(),
            session_id: session_id.to_owned(),
            input: json!({"source": source}),
            managed: false,
            decision_only: false,
            budget: Duration::from_secs(10),
            non_interactive: true,
        },
    )
    .await;
    super::tool_runtime::emit_context_reminder(
        sessions,
        session_id,
        "SessionStart",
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
        registry.sync(session_id, &paths).await;
    }
}
