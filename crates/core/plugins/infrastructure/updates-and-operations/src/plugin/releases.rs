use crate::releases::{ReleaseQueryConfig, ReleaseQueryRuntime};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service, ServiceLookupError};
use identity_and_credentials_contracts::services::AuthenticatedUserProfileService;
use std::{io, sync::Arc};
use tokio::sync::watch;
use updates_and_operations_contracts::service::UpdateFacadeService;

pub struct ReleaseQueryPlugin {
    shutdown: watch::Sender<bool>,
}

impl ReleaseQueryPlugin {
    pub fn new(shutdown: watch::Sender<bool>) -> Self {
        Self { shutdown }
    }
}

impl Plugin for ReleaseQueryPlugin {
    type Config = ReleaseQueryConfig;
    type Input = ReleaseQueryConfig;
    type PrepareError = std::convert::Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        UpdateFacadeService::NAME
    }

    fn prepare(&self, config: ReleaseQueryConfig) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<AuthenticatedUserProfileService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let profile_source = match ctx.service_snapshot::<AuthenticatedUserProfileService>() {
            Ok(profile) => Some(profile),
            Err(ServiceLookupError::Missing { .. }) => None,
            Err(error) => return Err(io::Error::other(error)),
        };
        let runtime = Arc::new(ReleaseQueryRuntime::new(
            config.clone(),
            ctx.cancellation(),
            self.shutdown.subscribe(),
            self.shutdown.clone(),
            profile_source,
        )?);
        let scheduler = runtime.start_scheduler();
        let owned = runtime.clone();
        ctx.defer("update scheduler and operations", move || async move {
            owned.drain(scheduler).await
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(UpdateFacadeService::new(runtime)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
