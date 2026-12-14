use crate::request_log::{recording, writer::Queue};
use cac_llm_contracts::services::RequestLog;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ServiceRef};
use core_contracts::SessionId;
use std::path::PathBuf;
use std::{convert::Infallible, io, sync::Arc};

/// Records each model attempt in the owning session's private data directory.
pub struct LlmRequestPlugin;

impl LlmRequestPlugin {
    /// Read the opt-out once at host startup.
    pub fn enabled_from_env() -> bool {
        crate::env_access::request_log_enabled()
    }
}

impl Plugin for LlmRequestPlugin {
    type Config = bool;
    type Input = bool;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "llm-request"
    }
    fn prepare(&self, enabled: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(enabled)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<SessionService>()
    }
    async fn apply(&self, ctx: PluginRunContext, enabled: &Self::Input) -> io::Result<()> {
        let sessions = ctx.get::<SessionService>().map_err(io::Error::other)?;

        let queue = match enabled.then(|| {
            let sessions = sessions.clone();
            Queue::start(move |id| persistent_directory(&sessions, &id.into()))
        }) {
            Some(Ok((queue, thread))) => {
                let retiring = queue.clone();
                ctx.defer("drain llm request records", move || async move {
                    retiring.close();
                    if !matches!(
                        tokio::task::spawn_blocking(move || thread.join()).await,
                        Ok(Ok(()))
                    ) {
                        tracing::warn!("model request recorder stopped unexpectedly");
                    }
                    Ok::<_, Infallible>(())
                })
                .map_err(io::Error::other)?;
                Some(queue)
            }
            Some(Err(error)) => {
                tracing::warn!(error.type = ?error.kind(), "model request recorder could not start");
                None
            }
            None => None,
        };
        ctx.provide(Arc::new(RequestLog::new(move |info| {
            let queue = queue.as_ref()?;
            let dir = persistent_directory(&sessions, info.session)?;
            Some(recording::wrap(info, dir.join("llm"), queue.clone()))
        })))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

fn persistent_directory(sessions: &ServiceRef<SessionService>, id: &SessionId) -> Option<PathBuf> {
    sessions
        .call(|s, _| {
            if s.api.is_persistence_disabled(id).ok()? || id.as_str().contains(['/', '\\', ':']) {
                return None;
            }
            let dir = s.api.get_session_data_dir(id).ok()?;
            (dir.is_absolute() && dir.file_name()? == id.as_str()).then_some(dir)
        })
        .ok()?
}
