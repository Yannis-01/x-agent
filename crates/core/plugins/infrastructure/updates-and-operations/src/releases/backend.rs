use super::ReleaseQueryConfig;
use http_body_util::{BodyExt, Empty, LengthLimitError, Limited};
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use identity_and_credentials_contracts::identity::AuthenticatedUserProfile;
use serde::{Deserialize, de::DeserializeOwned};
use std::{io, time::Duration};
use updates_and_operations_contracts::updates::{ReleasePackage, UpdateError};
use url::{Host, Url};

mod tls;

const RESPONSE_LIMIT: usize = 512 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(crate) struct ReleaseBackend(Client<HttpsConnector<HttpConnector>, Empty<Bytes>>);

impl ReleaseBackend {
    pub(crate) fn new() -> io::Result<Self> {
        let connector = HttpsConnectorBuilder::new()
            .with_tls_config(tls::client_config()?)
            .https_or_http()
            .enable_http1()
            .build();
        Ok(Self(Client::builder(TokioExecutor::new()).build(connector)))
    }

    pub(crate) async fn force(
        &self,
        config: &ReleaseQueryConfig,
        profile: Option<&AuthenticatedUserProfile>,
    ) -> Result<Option<ForceRule>, UpdateError> {
        let Some(mut endpoint) = config.force_endpoint.clone() else {
            return Ok(None);
        };
        endpoint.query_pairs_mut().extend_pairs([
            ("packageVersion", config.version.as_str()),
            ("commitId", config.commit_id.as_deref().unwrap_or("")),
            ("buildTime", config.build_time.as_deref().unwrap_or("")),
            ("packageType", &config.package_type),
            ("packageClientType", &config.client_type),
        ]);
        self.read(endpoint, &config.version, profile)
            .await
            .map(Some)
    }

    pub(crate) async fn latest(
        &self,
        config: &ReleaseQueryConfig,
        profile: Option<&AuthenticatedUserProfile>,
    ) -> Result<Option<Vec<ReleasePackage>>, UpdateError> {
        let Some(mut endpoint) = config.latest_endpoint.clone() else {
            return Ok(None);
        };
        endpoint.query_pairs_mut().extend_pairs([
            ("packageClientType", config.client_type.as_str()),
            ("version", &config.version),
            ("ip", ""),
            ("packageType", &config.package_type),
        ]);
        self.read::<LatestPackages>(endpoint, &config.version, profile)
            .await
            .map(|response| Some(response.data.into_iter().map(Into::into).collect()))
    }

    pub(super) async fn access(
        &self,
        config: &ReleaseQueryConfig,
        profile: Option<&AuthenticatedUserProfile>,
    ) -> Result<Option<AccessResponse>, UpdateError> {
        let Some(mut endpoint) = config.access_endpoint.clone() else {
            return Ok(None);
        };
        endpoint.query_pairs_mut().extend_pairs([
            ("packageClientType", config.client_type.as_str()),
            ("packageType", &config.package_type),
            ("packageVersion", &config.version),
        ]);
        self.read(endpoint, &config.version, profile)
            .await
            .map(Some)
    }

    pub(super) async fn open_asset(&self, asset: &Url) -> Result<Response<Incoming>, UpdateError> {
        if !valid_url(asset) {
            return Err(UpdateError::UnsupportedPackage);
        }
        let request = Request::get(asset.as_str())
            .header("accept", "application/octet-stream")
            .body(Empty::new())
            .map_err(|_| UpdateError::DownloadFailed)?;
        let response = self
            .0
            .request(request)
            .await
            .map_err(|_| UpdateError::DownloadFailed)?;
        if response.status() != StatusCode::OK
            || response.headers().contains_key(header::CONTENT_ENCODING)
        {
            return Err(UpdateError::DownloadFailed);
        }
        Ok(response)
    }

    async fn read<T: DeserializeOwned>(
        &self,
        endpoint: Url,
        product_version: &str,
        profile: Option<&AuthenticatedUserProfile>,
    ) -> Result<T, UpdateError> {
        use UpdateError::{Network, Timeout, Unavailable};
        let mut request = Request::get(endpoint.as_str())
            .header("accept", "application/json")
            .body(Empty::new())
            .map_err(|_| Unavailable)?;
        if !product_version.is_empty()
            && let Ok(value) = header::HeaderValue::from_str(product_version)
        {
            request
                .headers_mut()
                .insert("x-agent-client-version", value);
        }
        if let Some(profile) = profile
            && let (Some(account), Some(department)) = (
                profile_header(&profile.account),
                profile_header(&profile.department),
            )
        {
            request
                .headers_mut()
                .insert("x-agent-user-account", account);
            request
                .headers_mut()
                .insert("x-agent-user-department", department);
        }
        tokio::time::timeout(QUERY_TIMEOUT, async {
            let response = self.0.request(request).await.map_err(|_| Network)?;
            match response.status() {
                StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => return Err(Timeout),
                status if status.is_server_error() => return Err(Network),
                status if !status.is_success() => return Err(Unavailable),
                _ => {}
            }
            let body = Limited::new(response.into_body(), RESPONSE_LIMIT)
                .collect()
                .await
                .map_err(|error| {
                    if error.is::<LengthLimitError>() {
                        Unavailable
                    } else {
                        Network
                    }
                })?;
            serde_json::from_slice(&body.to_bytes()).map_err(|_| Unavailable)
        })
        .await
        .map_err(|_| Timeout)?
    }
}

fn profile_header(field: &str) -> Option<header::HeaderValue> {
    if field.is_empty() || field.trim() != field {
        return None;
    }
    let mut value = header::HeaderValue::from_str(field).ok()?;
    value.set_sensitive(true);
    Some(value)
}

pub(crate) fn valid_url(url: &Url) -> bool {
    let loopback = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https" || url.scheme() == "http" && loopback)
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ForceRule {
    // The force service can explicitly send null to withdraw its requirement.
    #[serde(default, deserialize_with = "read_force_payload")]
    pub data: Option<Option<String>>,
    pub package_version: Option<String>,
    pub commit_id: Option<String>,
    pub build_time: Option<String>,
    pub package_type: Option<String>,
    pub sha256: Option<String>,
    pub signature_url: Option<String>,
    pub gray_group: Option<String>,
    pub release_notes: Option<String>,
    pub code: Option<u16>,
}

fn read_force_payload<'de, D>(value: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(value).map(Some)
}

#[derive(Deserialize)]
struct LatestPackages {
    data: Vec<BackendPackage>,
}

#[derive(Deserialize)]
pub(super) struct AccessResponse {
    pub code: u16,
    pub data: AccessData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccessData {
    pub allowed: bool,
    pub latest_packages: Option<Vec<BackendPackage>>,
    pub denied_reason: Option<String>,
    pub required_upgrade_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BackendPackage {
    package_version: String,
    package_type: String,
    download_url: String,
    signature_url: Option<String>,
    #[serde(default)]
    package_name: String,
    tag: Option<String>,
    create_time: Option<String>,
    commit_id: Option<String>,
    build_time: Option<String>,
    sha256: Option<String>,
    gray_group: Option<String>,
    release_notes: Option<String>,
}

impl From<BackendPackage> for ReleasePackage {
    fn from(item: BackendPackage) -> Self {
        Self {
            version: item.package_version,
            package_type: item.package_type,
            download_url: item.download_url,
            signature_url: item.signature_url,
            package_name: item.package_name,
            tag: item.tag,
            create_time: item.create_time,
            commit_id: item.commit_id,
            build_time: item.build_time,
            sha256: item.sha256,
            gray_group: item.gray_group,
            release_notes: item.release_notes,
        }
    }
}
