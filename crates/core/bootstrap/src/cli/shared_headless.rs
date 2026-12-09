//! A shared print command is only a connection; the host owns the execution.
use codeagent_plugin_cli_headless_commands::{HeadlessAccepted, HeadlessOutcome, HeadlessRequest};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use std::{io, net::SocketAddr, time::Duration};
use zeroize::Zeroizing;

pub(super) const PATH: &str = "/api/v2/host/headless";
const WAIT_TIMEOUT: Duration = Duration::from_secs(1800);

pub(super) async fn run(mut request: HeadlessRequest) -> io::Result<HeadlessOutcome> {
    let endpoint = request.sdk_url.take();
    let payload = serde_json::to_vec(&request)?;
    if payload.len() > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shared headless request exceeds 64 KiB",
        ));
    }
    let (address, token) = match endpoint {
        Some(url) => {
            let address = explicit_endpoint(&url)?;
            let token = agent_local_credentials::client_token(address)
                .map_err(io::Error::other)?
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "explicit shared endpoint requires an authorized client credential",
                    )
                })?;
            (address, Zeroizing::new(token.as_str().to_owned()))
        }
        None => {
            let directory = super::resident_data_dir::default_data_dir()?;
            let connection = tokio::task::spawn_blocking(move || {
                super::service_manager::resident::connect(&directory)
            })
            .await
            .map_err(io::Error::other)??;
            (connection.address, Zeroizing::new(connection.token.clone()))
        }
    };
    let client: Client<HttpConnector, Full<Bytes>> =
        Client::builder(TokioExecutor::new()).build_http();
    let bearer = Zeroizing::new(format!("Bearer {}", token.as_str()));
    let mut authorization =
        hyper::header::HeaderValue::from_str(&bearer).map_err(io::Error::other)?;
    authorization.set_sensitive(true);
    drop(token);
    let request = Request::post(format!("http://{address}{PATH}"))
        .header("content-type", "application/json")
        .header("authorization", authorization.clone())
        .body(Full::new(Bytes::from(payload)))
        .map_err(io::Error::other)?;
    let response = tokio::time::timeout(Duration::from_secs(30), client.request(request))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "shared headless wait expired; inspect the shared session before retrying",
            )
        })?
        .map_err(|_| {
            io::Error::other("shared headless connection failed; the task may still be running")
        })?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "shared headless request returned HTTP {}; no alternate host was started",
            response.status().as_u16()
        )));
    }
    let bytes = Limited::new(response.into_body(), 2 * 1024 * 1024)
        .collect()
        .await
        .map_err(|_| io::Error::other("shared headless response could not be read"))?
        .to_bytes();
    let accepted: HeadlessAccepted = serde_json::from_slice(&bytes)
        .map_err(|_| io::Error::other("invalid shared headless acceptance receipt"))?;
    let valid_id = |id: &str| {
        !id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    if !valid_id(&accepted.session_id) || !valid_id(&accepted.submission_id) {
        return Err(io::Error::other(
            "invalid shared headless acceptance identity",
        ));
    }
    let request = Request::get(format!(
        "http://{address}{PATH}/{}/{}",
        accepted.session_id, accepted.submission_id
    ))
    .header("authorization", authorization)
    .body(Full::new(Bytes::new()))
    .map_err(io::Error::other)?;
    let response = tokio::time::timeout(WAIT_TIMEOUT, client.request(request))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("shared headless wait expired after 1800 seconds; task ownership remains with the host; query session {} submission {} before resubmitting", accepted.session_id, accepted.submission_id),
            )
        })?
        .map_err(|_| {
            io::Error::other(
                "shared headless wait disconnected; inspect the session before resubmitting",
            )
        })?;
    if !response.status().is_success() {
        return Err(io::Error::other(
            "shared headless outcome is unavailable; task was not resubmitted",
        ));
    }
    let bytes = Limited::new(response.into_body(), 2 * 1024 * 1024)
        .collect()
        .await
        .map_err(|_| io::Error::other("shared headless outcome could not be read"))?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|_| io::Error::other("invalid shared headless outcome"))
}

fn explicit_endpoint(url: &str) -> io::Result<SocketAddr> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "--sdk-url requires http://<loopback-ip>:<port> without a path or query",
        )
    };
    let uri: hyper::Uri = url.parse().map_err(|_| invalid())?;
    let address: SocketAddr = uri
        .authority()
        .ok_or_else(invalid)?
        .as_str()
        .parse()
        .map_err(|_| invalid())?;
    if uri.scheme_str() != Some("http")
        || !address.ip().is_loopback()
        || address.port() == 0
        || uri
            .path_and_query()
            .is_some_and(|value| value.as_str() != "/")
    {
        return Err(invalid());
    }
    Ok(address)
}

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/shared_headless.rs"]
mod tests;
