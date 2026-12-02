//! FlagHub configuration endpoints and credential selection.

use crate::{InitError, LOG_TARGET, RefreshOutcome, model::ConfigPayload};
use reqwest::{
    Client, RequestBuilder, Response, StatusCode, Url,
    header::{AUTHORIZATION, HeaderValue},
    redirect::Policy,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::sync::PoisonError;
use std::{
    sync::{
        RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Request timeout when `FeatureFlagApiClientOptions::timeout_ms` is `None` (§6.6).
pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// Upper bound for one configuration response; larger bodies are treated as unavailable.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Construction options for [`FeatureFlagApiClient`] (detailed design §3.4).
#[derive(Default)]
pub struct FeatureFlagApiClientOptions {
    /// FlagHub backend base URL without the `/ff` path.
    pub base_url: String,
    /// Initial account token sent as `X-Auth-Token`.
    pub auth_token: Option<String>,
    /// Initial project credential sent as `Authorization: Bearer`.
    pub sdk_key: Option<String>,
    /// Request timeout; `None` or zero selects [`DEFAULT_TIMEOUT_MS`].
    pub timeout_ms: Option<u64>,
    /// Response body limit; defaults to `MAX_RESPONSE_BYTES`.
    pub max_response_bytes: Option<usize>,
}

/// HTTP client for the two FlagHub endpoints (detailed design §6).
///
/// Every failure path maps to `None`; the caller falls back to its cached snapshot.
pub struct FeatureFlagApiClient {
    client: Client,
    base_url: Url,
    credentials: RwLock<Credentials>,
    warned_unauthorized: AtomicBool,
    max_response_bytes: usize,
}

struct Credentials {
    sdk_key: Option<HeaderValue>,
    auth_token: Option<HeaderValue>,
}

pub(crate) enum Authorization {
    Project(HeaderValue),
    Account(HeaderValue),
    None,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

impl FeatureFlagApiClient {
    /// Validate the backend URL and credentials and build a client (detailed design §6.6).
    pub fn new(options: FeatureFlagApiClientOptions) -> Result<Self, InitError> {
        let mut base_url = Url::parse(&options.base_url).map_err(|_| InitError::InvalidUrl)?;
        if !matches!(base_url.scheme(), "http" | "https")
            || base_url.host_str().is_none()
            || !base_url.username().is_empty()
            || base_url.password().is_some()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
        {
            return Err(InitError::InvalidUrl);
        }
        base_url
            .path_segments_mut()
            .map_err(|_| InitError::InvalidUrl)?
            .pop_if_empty();
        let credentials = Credentials {
            sdk_key: project_key(options.sdk_key.as_deref())?,
            auth_token: account_token(options.auth_token.as_deref())?,
        };
        let timeout = options
            .timeout_ms
            .filter(|ms| *ms > 0)
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        let client = Client::builder()
            .timeout(Duration::from_millis(timeout))
            .redirect(Policy::none())
            .build()
            .map_err(|_| InitError::HttpClient)?;
        Ok(Self {
            client,
            base_url,
            credentials: RwLock::new(credentials),
            warned_unauthorized: AtomicBool::new(false),
            max_response_bytes: options
                .max_response_bytes
                .filter(|limit| *limit > 0)
                .unwrap_or(MAX_RESPONSE_BYTES),
        })
    }

    /// Replace the account token; an empty string clears it (detailed design §6.7).
    pub fn set_auth_token(&self, token: String) -> Result<(), InitError> {
        self.credentials
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .auth_token = account_token(Some(&token))?;
        Ok(())
    }

    /// Replace the project credential; an empty string clears it (detailed design §6.7).
    pub fn set_sdk_key(&self, key: String) -> Result<(), InitError> {
        self.credentials
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .sdk_key = project_key(Some(&key))?;
        Ok(())
    }

    /// Fetch the published configuration version (detailed design §6.1).
    pub async fn fetch_version(&self) -> Option<i64> {
        let authorization = self.authorization(None).ok()?;
        self.version(&authorization).await.ok()
    }

    /// Fetch the configuration, optionally reporting the version already held (§6.2–6.4).
    pub async fn fetch_config(&self, version: Option<i64>) -> Option<ConfigPayload> {
        let authorization = self.authorization(None).ok()?;
        self.config(&authorization, version).await.ok()
    }

    pub(crate) fn authorization(
        &self,
        token: Option<&str>,
    ) -> Result<Authorization, RefreshOutcome> {
        let credentials = self
            .credentials
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(key) = &credentials.sdk_key {
            return Ok(Authorization::Project(key.clone()));
        }
        let account = match token {
            Some(token) => account_token(Some(token)).map_err(|_| RefreshOutcome::Unauthorized)?,
            None => credentials.auth_token.clone(),
        };
        Ok(account.map_or(Authorization::None, Authorization::Account))
    }

    pub(crate) async fn version(&self, auth: &Authorization) -> Result<i64, RefreshOutcome> {
        let request = self
            .request(&["ff", "config", "version"])
            .ok_or(RefreshOutcome::Unavailable)?;
        json(self.send(request, auth).await?, self.max_response_bytes).await
    }

    pub(crate) async fn config(
        &self,
        auth: &Authorization,
        version: Option<i64>,
    ) -> Result<ConfigPayload, RefreshOutcome> {
        let mut request = self
            .request(&["ff", "config"])
            .ok_or(RefreshOutcome::Unavailable)?;
        if let Some(version) = version {
            request = request.query(&[("version", version)]);
        }
        let data: Value = json(self.send(request, auth).await?, self.max_response_bytes).await?;
        if data.is_null() || data.as_object().is_some_and(|object| object.is_empty()) {
            return Err(RefreshOutcome::Unchanged);
        }
        serde_json::from_value(data).map_err(|_| RefreshOutcome::Unavailable)
    }

    fn request(&self, segments: &[&str]) -> Option<RequestBuilder> {
        let mut url = self.base_url.clone();
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(segments);
        Some(self.client.get(url))
    }

    async fn send(
        &self,
        request: RequestBuilder,
        auth: &Authorization,
    ) -> Result<Response, RefreshOutcome> {
        let request = match auth {
            Authorization::Project(key) => request.header(AUTHORIZATION, key.clone()),
            Authorization::Account(token) => request.header("X-Auth-Token", token.clone()),
            Authorization::None => request,
        };
        let response = request
            .send()
            .await
            .map_err(|_| RefreshOutcome::Unavailable)?;
        match response.status() {
            StatusCode::NOT_MODIFIED => Err(RefreshOutcome::Unchanged),
            StatusCode::UNAUTHORIZED => {
                if !self.warned_unauthorized.swap(true, Ordering::Relaxed) {
                    match auth {
                        Authorization::Project(_) => tracing::warn!(
                            target: LOG_TARGET,
                            "[feature-flag] 配置拉取失败：sdkKey 无效或已失效，请重新获取。"
                        ),
                        _ => tracing::warn!(
                            target: LOG_TARGET,
                            "[feature-flag] 配置拉取失败：缺少 sdkKey。请通过 FF_SDK_KEY 环境变量或 init({{ sdkKey }}) 配置项目标识。"
                        ),
                    }
                }
                Err(RefreshOutcome::Unauthorized)
            }
            status if status.is_success() => Ok(response),
            _ => Err(RefreshOutcome::Unavailable),
        }
    }
}

fn project_key(key: Option<&str>) -> Result<Option<HeaderValue>, InitError> {
    key.filter(|value| !value.is_empty())
        .map(|key| sensitive_header(&format!("Bearer {key}")).map_err(|_| InitError::InvalidKey))
        .transpose()
}

fn account_token(token: Option<&str>) -> Result<Option<HeaderValue>, InitError> {
    token
        .filter(|value| !value.is_empty())
        .map(|token| sensitive_header(token).map_err(|_| InitError::InvalidToken))
        .transpose()
}

fn sensitive_header(value: &str) -> Result<HeaderValue, reqwest::header::InvalidHeaderValue> {
    let mut header = HeaderValue::from_str(value)?;
    header.set_sensitive(true);
    Ok(header)
}

async fn json<T: DeserializeOwned>(
    mut response: Response,
    max_bytes: usize,
) -> Result<T, RefreshOutcome> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(RefreshOutcome::Unavailable);
    }
    // Bound the buffer even when the server does not report a Content-Length.
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| RefreshOutcome::Unavailable)?
    {
        let next_len = body
            .len()
            .checked_add(chunk.len())
            .filter(|length| *length <= max_bytes)
            .ok_or(RefreshOutcome::Unavailable)?;
        if next_len > body.capacity() {
            let capacity = body
                .capacity()
                .saturating_mul(2)
                .max(next_len)
                .min(max_bytes);
            body.try_reserve_exact(capacity - body.len())
                .map_err(|_| RefreshOutcome::Unavailable)?;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<Envelope<T>>(&body)
        .map(|envelope| envelope.data)
        .map_err(|_| RefreshOutcome::Unavailable)
}
