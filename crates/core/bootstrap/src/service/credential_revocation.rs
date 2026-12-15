//! Adapt the local access checks to the identity plugin's HTTP routes.

use super::{LocalAccess, stop_control::TrustedLauncher};
use axum::{
    Extension,
    extract::Request,
    middleware::{self, Next},
    response::Response,
};
use codeagent_plugin_identity_and_credentials::{
    DeviceCredentials,
    revocation_http::{self, RevocationAccess},
};
use tokio::sync::watch;

pub(super) use revocation_http::{LOGOUT, REVOKE_DEVICE, forbidden};

#[derive(Clone, Copy)]
pub(crate) struct CanLogout;

pub(super) fn routes(
    credentials: Option<DeviceCredentials>,
    shutdown: watch::Receiver<bool>,
) -> agent_plugin_http::HostRoutes {
    revocation_http::routes(credentials, shutdown).route_layer(middleware::from_fn(bind_access))
}

async fn bind_access(
    Extension(access): Extension<LocalAccess>,
    mut request: Request,
    next: Next,
) -> Response {
    let launcher = request.extensions().get::<TrustedLauncher>().is_some();
    request.extensions_mut().insert(RevocationAccess {
        launcher,
        instance_lease: access.instance_lease(),
    });
    if let Some(device) = access.resident_device() {
        request
            .extensions_mut()
            .insert(revocation_http::OnLogout(device.logout.clone()));
    }
    next.run(request).await
}

#[cfg(test)]
#[path = "../../tests/unit/service/credential_revocation/tests.rs"]
mod tests;
