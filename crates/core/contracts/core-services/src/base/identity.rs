//! 设备身份和已登录用户资料服务槽。
pub use core_contracts::identity::*;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

#[derive(Clone, Default)]
pub struct AuthenticatedUserProfileSnapshot {
    pub revision: u64,
    pub profile: Option<Arc<AuthenticatedUserProfile>>,
}

/// Read-only profile view published to plugins and release consumers.
pub struct AuthenticatedUserProfileService(watch::Receiver<AuthenticatedUserProfileSnapshot>);

/// Write handle retained by the trusted authentication provider.
pub struct AuthenticatedUserProfilePublisher(watch::Sender<AuthenticatedUserProfileSnapshot>);

impl Default for AuthenticatedUserProfilePublisher {
    fn default() -> Self {
        Self(watch::Sender::new(
            AuthenticatedUserProfileSnapshot::default(),
        ))
    }
}

impl AuthenticatedUserProfilePublisher {
    /// Publish a verified profile or clear it on logout or session replacement.
    pub fn publish(&self, profile: Option<AuthenticatedUserProfile>) {
        self.0.send_modify(|snapshot| {
            snapshot.revision = snapshot.revision.wrapping_add(1);
            snapshot.profile = profile.map(Arc::new);
        });
    }

    pub fn service(&self) -> Arc<AuthenticatedUserProfileService> {
        Arc::new(AuthenticatedUserProfileService(self.0.subscribe()))
    }
}

impl AuthenticatedUserProfileService {
    pub fn snapshot(&self) -> AuthenticatedUserProfileSnapshot {
        self.0.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<AuthenticatedUserProfileSnapshot> {
        self.0.clone()
    }
}

impl cordis_rs::Service for AuthenticatedUserProfileService {
    const NAME: &'static str = "codeagent.identity.authenticated_user_profile.v1";
}

pub trait DeviceCredentialsBackend: Send + Sync + 'static {
    fn register_device(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<(), CredentialError>;
    fn issue_token(
        &self,
        device_id: &str,
        scopes: &[TokenScope],
        ttl: Duration,
    ) -> Result<IssuedToken, CredentialError>;
    fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialError>;
    fn authenticate(
        &self,
        presented_secret: &str,
        required_scope: TokenScope,
    ) -> Result<Option<DevicePrincipal>, CredentialError>;
    fn authenticate_any(
        &self,
        secret: &str,
        scopes: &[TokenScope],
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        for scope in scopes {
            if let Some(principal) = self.authenticate(secret, *scope)? {
                return Ok(Some(principal));
            }
        }
        Ok(None)
    }
    fn browser_read_principal(
        &self,
        digest: &str,
    ) -> Result<Option<DevicePrincipal>, CredentialError>;
    fn revoke_token(&self, token_id: &str) -> Result<bool, CredentialError>;
    fn revoke_device(&self, device_id: &str) -> Result<bool, CredentialError>;
    fn revoke_local_device(&self, device_id: &str) -> Result<bool, CredentialError>;
    fn revoke_presented(&self, secret: &str) -> Result<bool, CredentialError>;
    fn revocations(&self) -> watch::Receiver<()>;
    fn issue_browser_nonce(
        &self,
        launcher_token: &str,
        origin: &str,
        scopes: &[TokenScope],
        token_ttl: Duration,
    ) -> Result<Option<IssuedBrowserNonce>, CredentialError>;
    fn redeem_browser_nonce(
        &self,
        nonce: &str,
        device_id: &str,
        origin: &str,
    ) -> Result<Option<IssuedToken>, CredentialError>;
    fn browser_csrf_proof(&self, secret: &str) -> String;
    fn verify_browser_csrf(&self, secret: &str, proof: &str) -> bool;
}
#[derive(Clone)]
pub struct DeviceCredentials(Arc<dyn DeviceCredentialsBackend>);
impl DeviceCredentials {
    pub fn from_backend(backend: impl DeviceCredentialsBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn register_device(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<(), CredentialError> {
        self.0
            .register_device(device_id, owner_id, keychain_reference)
    }
    pub fn issue_token(
        &self,
        device_id: &str,
        scopes: &[TokenScope],
        ttl: Duration,
    ) -> Result<IssuedToken, CredentialError> {
        self.0.issue_token(device_id, scopes, ttl)
    }
    pub fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialError> {
        self.0
            .device_binding_revoked(device_id, owner_id, keychain_reference)
    }
    pub fn authenticate(
        &self,
        presented_secret: &str,
        required_scope: TokenScope,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.0.authenticate(presented_secret, required_scope)
    }
    pub fn authenticate_any(
        &self,
        secret: &str,
        scopes: &[TokenScope],
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.0.authenticate_any(secret, scopes)
    }
    pub fn browser_read_principal(
        &self,
        digest: &str,
    ) -> Result<Option<DevicePrincipal>, CredentialError> {
        self.0.browser_read_principal(digest)
    }
    pub fn revoke_token(&self, token_id: &str) -> Result<bool, CredentialError> {
        self.0.revoke_token(token_id)
    }
    pub fn revoke_device(&self, device_id: &str) -> Result<bool, CredentialError> {
        self.0.revoke_device(device_id)
    }
    pub fn revoke_local_device(&self, device_id: &str) -> Result<bool, CredentialError> {
        self.0.revoke_local_device(device_id)
    }
    pub fn revoke_presented(&self, secret: &str) -> Result<bool, CredentialError> {
        self.0.revoke_presented(secret)
    }
    pub fn revocations(&self) -> watch::Receiver<()> {
        self.0.revocations()
    }
    pub fn issue_browser_nonce(
        &self,
        launcher_token: &str,
        origin: &str,
        scopes: &[TokenScope],
        token_ttl: Duration,
    ) -> Result<Option<IssuedBrowserNonce>, CredentialError> {
        self.0
            .issue_browser_nonce(launcher_token, origin, scopes, token_ttl)
    }
    pub fn redeem_browser_nonce(
        &self,
        nonce: &str,
        device_id: &str,
        origin: &str,
    ) -> Result<Option<IssuedToken>, CredentialError> {
        self.0.redeem_browser_nonce(nonce, device_id, origin)
    }
    pub fn browser_csrf_proof(&self, secret: &str) -> String {
        self.0.browser_csrf_proof(secret)
    }
    pub fn verify_browser_csrf(&self, secret: &str, proof: &str) -> bool {
        self.0.verify_browser_csrf(secret, proof)
    }
}
impl cordis_rs::Service for DeviceCredentials {
    const NAME: &'static str = "codeagent.credentials.devices";
}
pub struct DeviceCredentialStoreService(pub Arc<dyn DeviceCredentialStore>);
impl cordis_rs::Service for DeviceCredentialStoreService {
    const NAME: &'static str = "codeagent.storage.credentials";
}
impl DeviceCredentialStore for DeviceCredentialStoreService {
    fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialStoreError> {
        self.0
            .device_binding_revoked(device_id, owner_id, keychain_reference)
    }
    fn register_device_identity(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.0
            .register_device_identity(device_id, owner_id, keychain_reference, now)
    }
    fn insert_device_token(&self, token: NewDeviceToken<'_>) -> Result<bool, CredentialStoreError> {
        self.0.insert_device_token(token)
    }
    fn find_active_device_token(
        &self,
        token_hash: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<Option<StoredDevicePrincipal>, CredentialStoreError> {
        self.0
            .find_active_device_token(token_hash, instance_epoch, now)
    }
    fn revoke_device_token(
        &self,
        token_id: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.0.revoke_device_token(token_id, instance_epoch, now)
    }
    fn revoke_owned_device_identity(
        &self,
        device_id: &str,
        owner_id: Option<&str>,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.0
            .revoke_owned_device_identity(device_id, owner_id, now)
    }
}
