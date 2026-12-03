use context_management_contracts::{
    SessionProjection, SessionProjectionError, SessionProjectionReader,
};

use context_management_contracts::services::SessionProjectionService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionProjection {
    backend: Arc<dyn SessionProjectionReader>,
    cancellation: GenerationCancellation,
}

impl ManagedSessionProjection {
    fn active_read<T>(
        &self,
        read: impl FnOnce(&dyn SessionProjectionReader) -> Result<T, SessionProjectionError>,
    ) -> Result<T, SessionProjectionError> {
        if self.cancellation.is_cancelled() {
            return Err(SessionProjectionError);
        }
        let result = read(self.backend.as_ref());
        // 读取期间退役时，旧证据不能继续授权连接或发布响应。
        if self.cancellation.is_cancelled() {
            return Err(SessionProjectionError);
        }
        result
    }
}

impl SessionProjectionReader for ManagedSessionProjection {
    fn session_visible(
        &self,
        session_id: &str,
        owner: Option<&str>,
    ) -> Result<bool, SessionProjectionError> {
        self.active_read(|backend| backend.session_visible(session_id, owner))
    }

    fn turn_owned(&self, turn_id: &str, owner: &str) -> Result<bool, SessionProjectionError> {
        self.active_read(|backend| backend.turn_owned(turn_id, owner))
    }

    fn read_session_projection(
        &self,
        session_id: &str,
        owner: Option<&str>,
        schema_version: &str,
    ) -> Result<Option<SessionProjection>, SessionProjectionError> {
        self.active_read(|backend| {
            backend.read_session_projection(session_id, owner, schema_version)
        })
    }
}

pub struct SessionProjectionPlugin;

impl Plugin for SessionProjectionPlugin {
    type Config = Arc<dyn SessionProjectionReader>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionProjectionService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SessionProjectionService::new(Arc::new(
            ManagedSessionProjection {
                backend: backend.clone(),
                cancellation: context.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
