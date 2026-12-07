use crate::hooks::HooksHandle;
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeTarget, ConfigChanged,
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

pub(super) fn register(ctx: &PluginRunContext, engine: &HooksHandle) -> io::Result<()> {
    // STUB(SessionStart additionalContext still has no consumer in request
    // assembly; the hook itself fires once settings are prepared, so side
    // effects and environment scripts run for every new session.)
    let created = engine.clone();
    ctx.on(
        Listener::<SessionCreatedEvent>::observer(move |_, payload| {
            let engine = created.clone();
            async move {
                prepare(&engine, payload.session_id.as_str(), &payload.cwd).await;
                emit_session_start(
                    &engine,
                    payload.session_id.as_str(),
                    &payload.cwd,
                    "startup",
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
        ctx.on(
            Listener::<SessionStateRestoredEvent>::observer(move |_, payload| {
                let engine = restored.clone();
                let sessions = sessions.clone();
                async move {
                    if let Ok(Ok(cwd)) =
                        sessions.call(|service, _| service.api.get_cwd(&payload.session_id))
                    {
                        prepare(&engine, payload.session_id.as_str(), &cwd).await;
                        emit_session_start(&engine, payload.session_id.as_str(), &cwd, "resume")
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
            let cwd = change
                .project_root
                .clone()
                .or_else(|| std::env::current_dir().ok());
            if let (Some(source), Some(cwd)) = (config_change_source(&change.target), cwd) {
                super::event_result(
                    &engine,
                    ExecuteCodeAgentHookRequest {
                        invocation_id: None,
                        recheck: None,
                        hook_name: "ConfigChange".into(),
                        cwd,
                        session_id: String::new(),
                        input: json!({"source": source, "file_path": change.path}),
                        managed: false,
                        decision_only: false,
                        budget: Duration::from_secs(10),
                        non_interactive: true,
                    },
                )
                .await;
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
fn config_change_source(target: &ChangeTarget) -> Option<&'static str> {
    match target {
        ChangeTarget::SettingsLayer(
            ConfigSource::User | ConfigSource::UserLocal | ConfigSource::Additional,
        ) => Some("user_settings"),
        ChangeTarget::SettingsLayer(ConfigSource::Project) => Some("project_settings"),
        ChangeTarget::SettingsLayer(ConfigSource::Local) => Some("local_settings"),
        ChangeTarget::SettingsLayer(ConfigSource::Flag) => Some("policy_settings"),
        ChangeTarget::SettingsLayer(ConfigSource::Plugin) | ChangeTarget::GlobalStore => None,
    }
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
async fn emit_session_start(engine: &HooksHandle, session_id: &str, cwd: &Path, source: &str) {
    super::event_result(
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
}
