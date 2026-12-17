use super::BuiltinRuntime;

use codeagent_plugin_sdk_integration::plugin::updates::UpdateRoutesPlugin;
use codeagent_plugin_updates_and_operations::{ReleaseQueryConfig, ReleaseQueryPlugin};
use core_runtime_services::edge::UpdateRoutesService;
use identity_and_credentials_contracts::services::{
    AuthenticatedUserProfilePublisher, AuthenticatedUserProfileService,
};
use std::{io, sync::Arc};
use tokio::sync::watch;
use updates_and_operations_contracts::service::UpdateFacadeService;

#[derive(Clone)]
pub(crate) struct Available;

pub(super) async fn routes(
    runtime: &mut BuiltinRuntime,
    config: Option<ReleaseQueryConfig>,
    profile: Option<Arc<AuthenticatedUserProfilePublisher>>,
    shutdown: watch::Sender<bool>,
) -> io::Result<agent_plugin_http::HostRoutes> {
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
                ReleaseQueryPlugin::new(shutdown.clone()),
                config,
            )
            .await?;
    }
    let routes = runtime
        .mount_service::<_, UpdateRoutesService>(UpdateRoutesPlugin, shutdown)
        .await?;
    Ok(routes.0.clone())
}
