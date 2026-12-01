use super::BuiltinRuntime;
use axum::Router;
use codeagent_plugin_sdk_integration::plugin::updates::UpdateRoutesPlugin;
use codeagent_plugin_updates_and_operations::{ReleaseQueryConfig, ReleaseQueryPlugin};
use core_services::{
    AuthenticatedUserProfilePublisher, AuthenticatedUserProfileService, UpdateFacadeService,
    edge::UpdateRoutesService,
};
use std::{io, sync::Arc};
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Available;

pub(super) async fn routes(
    runtime: &mut BuiltinRuntime,
    config: Option<ReleaseQueryConfig>,
    profile: Option<Arc<AuthenticatedUserProfilePublisher>>,
    shutdown: watch::Sender<bool>,
) -> io::Result<Router> {
    if let Some(config) = config {
        if let Some(profile) = profile {
            runtime
                .mount_service::<_, AuthenticatedUserProfileService>(
                    codeagent_plugin_identity_and_credentials::PublishAuthenticatedUserProfilePlugin,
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
