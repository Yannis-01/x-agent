//! A shared print command is only a connection; the host owns the execution.
use codeagent_plugin_cli_headless_commands::{
    HeadlessAccepted, HeadlessOutcome, HeadlessRequest, SharedHeadlessPlugin,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use std::{io, net::SocketAddr, time::Duration};
use zeroize::Zeroizing;

pub(super) const PATH: &str = SharedHeadlessPlugin::PATH;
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
                super::service_manager::resident::connect(
                    &directory,
                    super::service_manager::resident::Open::Automatic,
                )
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
    let bytes = exchange(&client, request, Duration::from_secs(30))
        .await
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{error}. Check acceptance before retrying"),
            )
        })?;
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
    let result = async {
        let path = SharedHeadlessPlugin::result_path(&accepted.session_id, &accepted.submission_id);
        let request = Request::get(format!("http://{address}{path}"))
            .header("authorization", authorization)
            .body(Full::new(Bytes::new()))
            .map_err(io::Error::other)?;
        let bytes = exchange(&client, request, WAIT_TIMEOUT).await?;
        serde_json::from_slice(&bytes)
            .map_err(|_| io::Error::other("invalid shared headless outcome"))
    }
    .await;
    result.map_err(|error| with_receipt(error, &accepted))
}

fn with_receipt(error: io::Error, accepted: &HeadlessAccepted) -> io::Error {
    io::Error::new(
        error.kind(),
        format!(
            "{error}. The host owns the task. Query session {} submission {} before resubmitting",
            accepted.session_id, accepted.submission_id
        ),
    )
}

async fn exchange(
    client: &Client<HttpConnector, Full<Bytes>>,
    request: Request<Full<Bytes>>,
    budget: Duration,
) -> io::Result<Bytes> {
    tokio::time::timeout(budget, async {
        let response = client
            .request(request)
            .await
            .map_err(|_| io::Error::other("shared headless connection failed"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(io::Error::other(format!(
                "shared headless request returned HTTP {}",
                status.as_u16()
            )));
        }
        let body = Limited::new(response.into_body(), 2 * 1024 * 1024)
            .collect()
            .await
            .map_err(|_| io::Error::other("shared headless response could not be read"))?;
        Ok(body.to_bytes())
    })
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "shared headless wait expired after {} seconds",
                budget.as_secs()
            ),
        )
    })?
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
