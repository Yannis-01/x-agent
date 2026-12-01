use super::BuiltinRuntime;
use axum::Router;
use codeagent_plugin_sdk_integration::plugin::updates::UpdateRoutesPlugin;
use codeagent_plugin_updates_and_operations::{ReleaseQueryConfig, ReleaseQueryPlugin};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, Service};
use core_services::{
    AuthenticatedUserProfileService, UpdateFacadeService, edge::UpdateRoutesService,
};
use std::{convert::Infallible, io, sync::Arc};
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Available;

pub(super) async fn routes(
    runtime: &mut BuiltinRuntime,
    config: Option<ReleaseQueryConfig>,
    profile: Option<Arc<AuthenticatedUserProfileService>>,
    shutdown: watch::Sender<bool>,
) -> io::Result<Router> {
    if let Some(config) = config {
        if let Some(profile) = profile {
            runtime
                .mount_service::<_, AuthenticatedUserProfileService>(
                    PublishAuthenticatedUserProfile,
                    profile,
                )
                .await?;
        }
        runtime
            .mount_service::<_, UpdateFacadeService>(
                ReleaseQueryPlugin::new(shutdown.subscribe()),
                config,
            )
            .await?;
    }
    let routes = runtime
        .mount_service::<_, UpdateRoutesService>(UpdateRoutesPlugin, shutdown)
        .await?;
    Ok(routes.0.clone())
}

struct PublishAuthenticatedUserProfile;

impl Plugin for PublishAuthenticatedUserProfile {
    type Config = Arc<AuthenticatedUserProfileService>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        AuthenticatedUserProfileService::NAME
    }

    fn prepare(&self, profile: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(profile)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, profile: &Self::Input) -> io::Result<()> {
        ctx.provide(profile.clone()).map_err(io::Error::other)?;
        Ok(())
    }
}
