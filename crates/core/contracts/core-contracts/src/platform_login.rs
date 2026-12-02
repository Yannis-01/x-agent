//! Provider-neutral platform account and login operations.

use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};
use zeroize::Zeroizing;

/// Major revision of the host/provider Rust contract.
pub const LOGIN_PROVIDER_API_MAJOR: u16 = 1;

/// Storage and authorization scope resolved by the trusted entry point.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct LoginScope(String);

impl LoginScope {
    /// Construct a bounded scope identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, LoginError> {
        let value = value.into();
        validate_identifier(&value)?;
        Ok(Self(value))
    }

    /// The local user's default scope.
    pub fn global() -> Self {
        Self(String::from("global"))
    }

    /// Borrow the opaque scope identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Caller identity established by Core before invoking a login operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoginCaller(String);

impl LoginCaller {
    /// Construct a bounded opaque caller identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, LoginError> {
        let value = value.into();
        validate_identifier(&value)?;
        Ok(Self(value))
    }

    /// Borrow the caller identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn validate_identifier(value: &str) -> Result<(), LoginError> {
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err(LoginError::InvalidInput);
    }
    Ok(())
}

/// Opaque platform-generated login attempt identifier.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct AttemptId([u8; 24]);

impl AttemptId {
    /// Wrap randomly generated identifier bytes.
    pub fn from_bytes(bytes: [u8; 24]) -> Self {
        Self(bytes)
    }
}

/// Opaque secret for the trusted provider port only.
#[derive(Clone)]
pub struct LoginSecret(Zeroizing<String>);

impl LoginSecret {
    /// Wrap a nonempty bounded provider secret.
    pub fn new(value: String) -> Result<Self, LoginError> {
        let value = Zeroizing::new(value);
        if value.is_empty() || value.len() > 16_384 || value.chars().any(char::is_control) {
            return Err(LoginError::InvalidInput);
        }
        Ok(Self(value))
    }

    /// Borrow the secret at the trusted storage or outbound request boundary.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for LoginSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LoginSecret([REDACTED])")
    }
}

/// Optional 256-bit encryption key supplied by a trusted host.
pub struct PlatformLoginStorageKey(Zeroizing<[u8; 32]>);

impl PlatformLoginStorageKey {
    /// Wrap a host-managed key. Zero bytes are never accepted as a key.
    pub fn new(value: [u8; 32]) -> Result<Self, LoginError> {
        let value = Zeroizing::new(value);
        if value.iter().all(|byte| *byte == 0) {
            return Err(LoginError::InvalidInput);
        }
        Ok(Self(value))
    }

    /// Borrow key bytes at the storage encryption boundary.
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for PlatformLoginStorageKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PlatformLoginStorageKey([REDACTED])")
    }
}

/// Provider and issuer qualified account identity.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct PlatformAccountKey {
    /// Bound provider implementation ID.
    pub provider_id: String,
    /// Trusted authority configured by the host.
    pub authority: String,
    /// Organization or identity realm under this authority.
    pub domain: String,
    /// Stable subject under this domain.
    pub subject: String,
}

/// Verified identity plus optional display-only fields.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PlatformAccount {
    /// Full identity binding.
    pub key: PlatformAccountKey,
    /// Display name from the verified provider.
    pub display_name: Option<String>,
    /// Avatar URL from the verified provider.
    pub avatar_url: Option<String>,
    /// Email for display only.
    pub email: Option<String>,
}

/// Capabilities advertised by the selected provider.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LoginProviderCapabilities {
    /// Supports renewing a platform credential.
    pub refresh: bool,
    /// Supports revoking a platform credential.
    pub revoke: bool,
}

/// Trusted provider metadata checked during composition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoginProviderManifest {
    /// Revision of the Rust provider contract.
    pub api_major: u16,
    /// Configured provider identity.
    pub provider_id: String,
    /// Configured issuer or login site authority.
    pub authority: String,
    /// Supported optional operations.
    pub capabilities: LoginProviderCapabilities,
}

/// Health of provider configuration and backend, independent of user authorization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoginProviderReadiness {
    /// Provider can accept a login request.
    Ready,
    /// Provider currently cannot accept a login request.
    Unavailable,
}

/// Public information for a pending browser login.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoginInteraction {
    /// Browser verification address.
    pub verification_url: String,
    /// Optional short matching code shown to the user.
    pub user_code: Option<String>,
    /// Remaining lifetime of this interaction.
    pub expires_in: Duration,
    /// Minimum interval before asking the provider again.
    pub poll_interval: Duration,
}

/// A provider-verified result awaiting Core's durable commit.
#[derive(Debug)]
pub struct VerifiedLogin {
    /// Verified, qualified account identity.
    pub account: PlatformAccount,
    /// Opaque provider credential held inside the trusted boundary.
    pub credential: LoginSecret,
    /// UTC expiration in Unix seconds.
    pub expires_at: u64,
}

/// Result of initiating a remote login.
#[derive(Debug)]
pub enum ProviderBegin {
    /// Interaction requires user confirmation.
    Pending {
        /// Provider-owned continuation secret.
        attempt: LoginSecret,
        /// Public confirmation information.
        interaction: LoginInteraction,
    },
    /// Provider completed authorization synchronously.
    Authenticated(VerifiedLogin),
    /// Authorization ended without a session.
    Terminal(LoginTerminal),
}

/// Result of checking a pending remote login.
#[derive(Debug)]
pub enum ProviderPoll {
    /// Authorization remains pending.
    Pending {
        /// Minimum delay before the next remote check.
        retry_after: Duration,
    },
    /// Provider completed authorization.
    Authenticated(VerifiedLogin),
    /// Authorization ended without a session.
    Terminal(LoginTerminal),
}

/// A normal terminal state that did not commit a session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoginTerminal {
    /// User or provider denied authorization.
    Denied,
    /// Attempt timed out.
    Expired,
    /// Owner or host canceled the attempt.
    Cancelled,
}

/// Public session state published after durable commit.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LoginSession {
    /// Verified account and display fields.
    pub account: PlatformAccount,
    /// UTC expiration in Unix seconds.
    pub expires_at: u64,
    /// Advances on login, independently of refresh.
    pub login_version: u64,
    /// Advances when a credential is committed.
    pub credential_version: u64,
}

/// Observable result of a login operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LoginProgress {
    /// Authorization has yet to complete.
    AwaitingUser {
        /// Identifier bound to the trusted caller and scope.
        attempt_id: AttemptId,
        /// Public browser confirmation information.
        interaction: LoginInteraction,
    },
    /// Login was verified and durably committed.
    Authenticated(LoginSession),
    /// Attempt ended without a new session.
    Terminal(LoginTerminal),
}

/// Local status, without contacting the provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoginStatus {
    /// Currently mounted login ability.
    pub provider_available: bool,
    /// Present while the committed session has not expired or been revoked.
    pub session: Option<LoginSession>,
}

/// Why a caller is renewing a platform credential.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshReason {
    /// A caller explicitly requested renewal.
    Explicit,
    /// The locally observed deadline is approaching.
    Expiring,
    /// An authorized request encountered a credential rejection.
    Rejected,
}

/// Independent outcome of the remote side of local logout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteRevocation {
    /// The provider confirmed revocation.
    Revoked,
    /// No active session or supported provider operation.
    Skipped,
    /// Local logout succeeded and remote revocation could not be confirmed.
    Unconfirmed,
}

/// Result after the local logout commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogoutOutcome {
    /// Whether a stored session was cleared.
    pub had_session: bool,
    /// Remote revocation did not change the local result.
    pub remote: RemoteRevocation,
}

/// Sanitized platform error categories shared with providers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LoginError {
    /// No usable selected login provider.
    #[error("platform login provider unavailable")]
    ProviderUnavailable,
    /// Attempt does not exist in this caller's authorized scope.
    #[error("platform login attempt unavailable")]
    AttemptUnavailable,
    /// Current provider session cannot be renewed.
    #[error("platform account must sign in again")]
    ReauthenticationRequired,
    /// Untrusted input is outside the contract.
    #[error("invalid platform login input")]
    InvalidInput,
    /// Provider does not support this operation.
    #[error("platform login operation unsupported")]
    UnsupportedOperation,
    /// An older operation can no longer commit.
    #[error("stale platform login result")]
    StaleResult,
    /// Platform credential storage did not finish the requested operation.
    #[error("platform login credential storage unavailable")]
    Storage,
}
