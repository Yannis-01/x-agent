//! 可信本机启动器申请浏览器的一次性连接码。

use crate::{
    ClientError,
    transport::{LoopbackTransport, REQUEST_TIMEOUT},
    wire::is_lower_hex_digest,
};
use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;
use std::{fmt, net::SocketAddr};
use zeroize::Zeroizing;

pub struct BrowserBootstrap(LoopbackTransport);

pub struct BrowserConnectionCode {
    pub origin: String,
    pub device_id: String,
    pub expires_at: u64,
    nonce: Zeroizing<String>,
}

impl BrowserConnectionCode {
    /// 只供用户显式复制到浏览器连接表单。
    pub fn expose_nonce(&self) -> &str {
        &self.nonce
    }
}

impl fmt::Debug for BrowserConnectionCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrowserConnectionCode")
            .field("origin", &self.origin)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct WireCode {
    origin: String,
    device_id: String,
    expires_at: u64,
    nonce: String,
}

impl BrowserBootstrap {
    /// 托管启动器的专用凭据与普通本机客户端凭据隔离。
    pub fn from_system_credentials(address: SocketAddr) -> Result<Self, ClientError> {
        let token = agent_local_credentials::browser_bootstrap_token(address)
            .map_err(|_| {
                ClientError::Protocol("browser bootstrap credential storage is unavailable")
            })?
            .ok_or(ClientError::Protocol(
                "a native browser bootstrap credential is required",
            ))?;
        Self::from_token(address, token.as_str())
    }

    pub fn from_token(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        LoopbackTransport::new(address, Some(token)).map(Self)
    }

    pub async fn issue(&self) -> Result<BrowserConnectionCode, ClientError> {
        let wire: WireCode = self
            .0
            .json_with_status(
                Method::POST,
                "/api/v1/auth/browser/issue",
                Some(json!({})),
                REQUEST_TIMEOUT,
                Some(StatusCode::CREATED),
            )
            .await?;
        let nonce = Zeroizing::new(wire.nonce);
        let address = self.0.address();
        let authority = address.to_string();
        let authority = if address.port() == 80 {
            authority.strip_suffix(":80").unwrap_or(&authority)
        } else {
            &authority
        };
        if wire.origin != format!("http://{authority}")
            || wire.expires_at == 0
            || wire.device_id.is_empty()
            || wire.device_id.len() > 512
            || wire.device_id.trim() != wire.device_id
            || wire.device_id.chars().any(char::is_control)
            || !is_lower_hex_digest(&nonce)
        {
            return Err(ClientError::Protocol(
                "invalid browser connection code binding",
            ));
        }
        Ok(BrowserConnectionCode {
            origin: wire.origin,
            device_id: wire.device_id,
            expires_at: wire.expires_at,
            nonce,
        })
    }
}
