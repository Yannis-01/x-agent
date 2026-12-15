//! Connect to a per-user background host and leave it running after client exit.
mod data_dir;
mod paths;
use crate::{
    ClientCredentials, ClientOptions, Directory, Transport, TransportBody, TransportError, v2,
};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{HeaderValue, Request, Response, header};
use http_body_util::{BodyExt, Full};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::Deserialize;
use std::{
    io,
    net::SocketAddr,
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, process::Command, sync::Mutex};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct ResidentOptions {
    /// Absolute path to the trusted host binary.
    pub binary_path: Option<PathBuf>,
    /// Identifies the shared host independently of the request workspace.
    pub data_dir: Option<PathBuf>,
    pub directory: Option<Directory>,
    pub credentials: Option<ClientCredentials>,
    pub startup_timeout: Duration,
    pub request_timeout: Option<Duration>,
}
impl ResidentOptions {
    pub fn new(binary_path: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            binary_path: Some(binary_path),
            data_dir: Some(data_dir),
            ..Self::default()
        }
    }
}
impl Default for ResidentOptions {
    fn default() -> Self {
        Self {
            binary_path: None,
            data_dir: None,
            directory: None,
            credentials: None,
            startup_timeout: Duration::from_secs(40),
            request_timeout: None,
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub enum ResidentError {
    #[error(
        "resident host discovery failed; check the host version and data directory permissions"
    )]
    Discovery,
    #[error("incompatible resident discovery protocol")]
    Protocol,
    #[error("resident startup timed out")]
    Timeout,
    #[error("resident service authentication failed")]
    Authentication,
    #[error("resident service rejected the device credential")]
    Unauthorized,
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Client(#[from] crate::SdkError),
}

#[derive(Deserialize)]
struct Grant {
    protocol: u8,
    instance_id: String,
    address: SocketAddr,
    token: String,
    expiry: u64,
}
impl Drop for Grant {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.token.zeroize();
    }
}
struct Host {
    binary: PathBuf,
    data: PathBuf,
}
impl Host {
    async fn grant(&self, startup_timeout: Option<Duration>) -> Result<Grant, ResidentError> {
        let mut command = Command::new(&self.binary);
        command
            .arg(if startup_timeout.is_some() {
                "resident-connect"
            } else {
                "resident-refresh"
            })
            .arg("--data-dir")
            .arg(&self.data);
        if let Some(timeout) = startup_timeout {
            command.arg("--timeout-ms").arg(
                u64::try_from(timeout.as_millis())
                    .unwrap_or(u64::MAX)
                    .to_string(),
            );
        }
        let mut child = command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut bytes = Zeroizing::new(Vec::new());
        child
            .stdout
            .take()
            .ok_or(ResidentError::Discovery)?
            .take(4097)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > 4096 || !child.wait().await?.success() {
            return Err(ResidentError::Discovery);
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Reply {
            Ready(Grant),
            Status(Status),
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Status {
            Timeout,
        }
        let g = match serde_json::from_slice(&bytes).map_err(|_| ResidentError::Discovery)? {
            Reply::Ready(grant) => grant,
            Reply::Status(Status::Timeout) => return Err(ResidentError::Timeout),
        };
        if g.protocol != 1 {
            return Err(ResidentError::Protocol);
        }
        if !g.address.ip().is_loopback()
            || g.address.port() == 0
            || g.instance_id.len() != 64
            || !g.instance_id.bytes().all(|b| b.is_ascii_hexdigit())
            || g.token.len() != 64
            || !g.token.bytes().all(|b| b.is_ascii_hexdigit())
            || g.expiry <= now()
        {
            return Err(ResidentError::Authentication);
        }
        Ok(g)
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
struct ResidentTransport {
    host: Host,
    authority: String,
    grant: Mutex<Grant>,
    http: Client<HttpConnector, Full<Bytes>>,
}
impl Transport for ResidentTransport {
    fn send(
        &self,
        mut req: Request<Bytes>,
    ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>> {
        Box::pin(async move {
            if req.uri().scheme_str() != Some("http")
                || req.uri().authority().map(|a| a.as_str()) != Some(self.authority.as_str())
            {
                return Err(ResidentError::Authentication.into());
            }
            let mut grant = self.grant.lock().await;
            if grant.expiry <= now().saturating_add(5) {
                let new = tokio::time::timeout(Duration::from_secs(10), self.host.grant(None))
                    .await
                    .map_err(|_| ResidentError::Timeout)??;
                if new.address != grant.address || new.instance_id != grant.instance_id {
                    return Err(ResidentError::Authentication.into());
                }
                *grant = new;
            }
            let mut auth =
                HeaderValue::from_str(&Zeroizing::new(format!("Bearer {}", grant.token)))?;
            auth.set_sensitive(true);
            drop(grant);
            req.headers_mut().insert(header::AUTHORIZATION, auth);
            req.headers_mut()
                .insert(header::HOST, self.authority.parse()?);
            let response = self.http.request(req.map(Full::new)).await?;
            Ok(response.map(|body| body.map_err(TransportError::from).boxed_unsync()))
        })
    }
}
/// A snapshot of the business credential for a running resident host.
pub struct ResidentConnection {
    url: String,
    grant: Grant,
}

impl ResidentConnection {
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn expose_token(&self) -> &str {
        &self.grant.token
    }
    /// Expiration time in Unix seconds.
    pub fn expires_at(&self) -> u64 {
        self.grant.expiry
    }
}

impl std::fmt::Debug for ResidentConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentConnection")
            .field("url", &self.url)
            .field("expires_at", &self.expires_at())
            .finish_non_exhaustive()
    }
}

/// Start or reuse the default host and return its current credential after an authenticated health check.
pub async fn ensure_resident_connection() -> Result<ResidentConnection, ResidentError> {
    let opts = ResidentOptions::default();
    let (url, transport) = tokio::time::timeout(opts.startup_timeout, ready_transport(&opts))
        .await
        .map_err(|_| ResidentError::Timeout)??;
    Ok(ResidentConnection {
        url,
        grant: transport.grant.into_inner(),
    })
}

/// Returns a v2 client to the existing host, starting it on demand.
pub async fn connect_or_start_resident() -> Result<v2::Client, ResidentError> {
    connect_or_start_resident_with_options(ResidentOptions::default()).await
}

/// Override individual settings while retaining automatic discovery for omitted paths.
pub async fn connect_or_start_resident_with_options(
    opts: ResidentOptions,
) -> Result<v2::Client, ResidentError> {
    tokio::time::timeout(opts.startup_timeout, async {
        let options = resident_client_options(opts).await?;
        Ok(v2::create_code_agent_client(options).await?)
    })
    .await
    .map_err(|_| ResidentError::Timeout)?
}

/// Resolve a shared host and return options with credential renewal attached.
/// Callers can add interceptors/transformers or select the Data client factory.
/// Dropping the options or any resulting client leaves the host running.
pub async fn resident_client_options(
    opts: ResidentOptions,
) -> Result<ClientOptions, ResidentError> {
    tokio::time::timeout(opts.startup_timeout, async {
        let (base, http) = ready_transport(&opts).await?;
        negotiate(&base, &http).await?;
        let creds = opts.credentials.unwrap_or_else(|| ClientCredentials {
            app_id: crate::sdk_app_id(),
            api_key: crate::sdk_api_key(),
        });
        let mut options = ClientOptions::new(base, creds.app_id, creds.api_key);
        options.fetch = Some(Arc::new(http));
        options.directory = opts.directory;
        options.timeout = opts.request_timeout;
        Ok(options)
    })
    .await
    .map_err(|_| ResidentError::Timeout)?
}

async fn negotiate(base: &str, http: &ResidentTransport) -> Result<(), ResidentError> {
    let request = Request::post(format!("{base}/api/v1/host/handshake"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Bytes::from_static(br#"{"protocol_range":"v1.0"}"#))
        .expect("numeric loopback URL");
    let response = http
        .send(request)
        .await
        .map_err(|e| ResidentError::Io(io::Error::other(e)))?;
    match response.status().as_u16() {
        // Older hosts have already passed the authenticated health probe.
        404 | 405 => return Ok(()),
        401 | 403 => return Err(ResidentError::Unauthorized),
        426 => return Err(ResidentError::Protocol),
        200 => {}
        _ => return Err(ResidentError::Discovery),
    }
    let bytes = http_body_util::Limited::new(response.into_body(), 16 * 1024)
        .collect()
        .await
        .map_err(|_| ResidentError::Protocol)?
        .to_bytes();
    let reply: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| ResidentError::Protocol)?;
    if reply["negotiated_protocol"] != "v1.0" {
        return Err(ResidentError::Protocol);
    }
    Ok(())
}

async fn ready_transport(
    opts: &ResidentOptions,
) -> Result<(String, ResidentTransport), ResidentError> {
    let binary = match &opts.binary_path {
        Some(path) => path.clone(),
        None => paths::binary()?,
    };
    let data = match &opts.data_dir {
        Some(path) => path.clone(),
        None => data_dir::default_data_dir()?,
    };
    if !binary.is_absolute() || !data.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "absolute binary and data directory required",
        )
        .into());
    }
    let host = Host {
        binary: binary.canonicalize()?,
        data,
    };
    let grant = host.grant(Some(opts.startup_timeout)).await?;
    let base = format!("http://{}", grant.address);
    let http = ResidentTransport {
        authority: grant.address.to_string(),
        host,
        grant: Mutex::new(grant),
        http: Client::builder(TokioExecutor::new())
            .retry_canceled_requests(false)
            .build(HttpConnector::new()),
    };
    let probe = Request::get(format!("{base}/api/v2/global/health"))
        .body(Bytes::new())
        .expect("numeric loopback URL");
    let status = http
        .send(probe)
        .await
        .map_err(|e| ResidentError::Io(io::Error::other(e)))?
        .status();
    if matches!(status.as_u16(), 401 | 403) {
        return Err(ResidentError::Unauthorized);
    }
    if !status.is_success() {
        return Err(ResidentError::Discovery);
    }
    Ok((base, http))
}
