//! Stable platform login service and trusted provider port.

use cordis_rs::Service;
use core_contracts::platform_login::{
    AttemptId, LoginCaller, LoginError, LoginProgress, LoginProviderManifest,
    LoginProviderReadiness, LoginScope, LoginSecret, LoginSession, LoginStatus, LogoutOutcome,
    ProviderBegin, ProviderPoll, RefreshReason, VerifiedLogin,
};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc};
use tokio::sync::watch;

/// Object-safe provider and platform operation result.
pub type LoginFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, LoginError>> + Send + 'a>>;

/// Versioned port implemented by a provider chosen by the trusted host.
pub trait LoginProvider: Send + Sync + 'static {
    /// Metadata fixed when the provider is mounted.
    fn manifest(&self) -> &LoginProviderManifest;

    /// Probe backend usability independently from beginning authorization.
    fn readiness(&self) -> LoginFuture<'_, LoginProviderReadiness>;

    /// Initiate authorization for an authorized scope.
    fn begin<'a>(&'a self, scope: &'a LoginScope) -> LoginFuture<'a, ProviderBegin>;

    /// Continue a provider-owned authorization attempt.
    fn poll<'a>(&'a self, attempt: &'a LoginSecret) -> LoginFuture<'a, ProviderPoll>;

    /// Best-effort cancellation of a still pending authorization.
    fn cancel<'a>(&'a self, attempt: &'a LoginSecret) -> LoginFuture<'a, ()>;

    /// Renew a provider credential for the same account.
    fn refresh<'a>(&'a self, credential: &'a LoginSecret) -> LoginFuture<'a, VerifiedLogin>;

    /// Best-effort revocation after local logout.
    fn revoke<'a>(&'a self, credential: &'a LoginSecret) -> LoginFuture<'a, ()>;
}

/// Provider publication held inside the trusted composition realm.
pub struct LoginProviderService {
    provider: Arc<dyn LoginProvider>,
    generation: u64,
}

impl LoginProviderService {
    /// Bind a provider to the generation chosen by bootstrap.
    pub fn new(provider: Arc<dyn LoginProvider>, generation: u64) -> Self {
        Self {
            provider,
            generation,
        }
    }

    /// Generation used to fence all responses from this publication.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Borrow the implementation only while holding the trusted service lease.
    pub fn provider(&self) -> &dyn LoginProvider {
        self.provider.as_ref()
    }
}

impl Service for LoginProviderService {
    const NAME: &'static str = "codeagent.identity.login_provider.v1";
}

/// Provider-neutral backing implementation of the platform login façade.
pub trait PlatformLoginBackend: Send + Sync + 'static {
    /// Create and bind an attempt to the caller and scope.
    fn begin<'a>(
        &'a self,
        caller: &'a LoginCaller,
        scope: &'a LoginScope,
    ) -> LoginFuture<'a, LoginProgress>;
    /// Check an attempt that belongs to this caller.
    fn poll<'a>(
        &'a self,
        caller: &'a LoginCaller,
        scope: &'a LoginScope,
        attempt: &'a AttemptId,
    ) -> LoginFuture<'a, LoginProgress>;
    /// Cancel an attempt that belongs to this caller.
    fn cancel<'a>(
        &'a self,
        caller: &'a LoginCaller,
        scope: &'a LoginScope,
        attempt: &'a AttemptId,
    ) -> LoginFuture<'a, LoginProgress>;
    /// Read local status and the current committed account, if any.
    fn status<'a>(&'a self, scope: &'a LoginScope) -> LoginFuture<'a, LoginStatus>;
    /// Refresh the current account without changing its identity.
    fn refresh<'a>(
        &'a self,
        scope: &'a LoginScope,
        reason: RefreshReason,
    ) -> LoginFuture<'a, LoginSession>;
    /// Commit local logout then attempt provider revocation.
    fn logout<'a>(&'a self, scope: &'a LoginScope) -> LoginFuture<'a, LogoutOutcome>;
}

/// Stable platform entry point. Intended callers establish authorization first.
pub struct PlatformLoginService(Arc<dyn PlatformLoginBackend>);

impl PlatformLoginService {
    /// Publish the platform's backing coordinator.
    pub fn new(backend: Arc<dyn PlatformLoginBackend>) -> Self {
        Self(backend)
    }

    /// Create and bind an attempt to the caller and scope.
    pub async fn begin(
        &self,
        caller: &LoginCaller,
        scope: &LoginScope,
    ) -> Result<LoginProgress, LoginError> {
        self.0.begin(caller, scope).await
    }

    /// Check an attempt that belongs to this caller.
    pub async fn poll(
        &self,
        caller: &LoginCaller,
        scope: &LoginScope,
        attempt: &AttemptId,
    ) -> Result<LoginProgress, LoginError> {
        self.0.poll(caller, scope, attempt).await
    }

    /// Cancel an attempt that belongs to this caller.
    pub async fn cancel(
        &self,
        caller: &LoginCaller,
        scope: &LoginScope,
        attempt: &AttemptId,
    ) -> Result<LoginProgress, LoginError> {
        self.0.cancel(caller, scope, attempt).await
    }

    /// Read local status and the current committed account, if any.
    pub async fn status(&self, scope: &LoginScope) -> Result<LoginStatus, LoginError> {
        self.0.status(scope).await
    }

    /// Refresh the current account without changing its identity.
    pub async fn refresh(
        &self,
        scope: &LoginScope,
        reason: RefreshReason,
    ) -> Result<LoginSession, LoginError> {
        self.0.refresh(scope, reason).await
    }

    /// Commit local logout then attempt provider revocation.
    pub async fn logout(&self, scope: &LoginScope) -> Result<LogoutOutcome, LoginError> {
        self.0.logout(scope).await
    }
}

impl Service for PlatformLoginService {
    const NAME: &'static str = "codeagent.identity.platform_login.v1";
}

/// Most recent durable account state for each scope, including expiration.
pub type PlatformAccountSnapshot = BTreeMap<LoginScope, LoginSession>;

/// Read-only producer-independent account view for trusted Core consumers.
pub struct PlatformAccountView(watch::Receiver<Arc<PlatformAccountSnapshot>>);

impl PlatformAccountView {
    /// Wrap the receiver. Holds no credential or profile write authority.
    pub fn new(receiver: watch::Receiver<Arc<PlatformAccountSnapshot>>) -> Self {
        Self(receiver)
    }

    /// Clone the latest published account state.
    pub fn snapshot(&self) -> Arc<PlatformAccountSnapshot> {
        self.0.borrow().clone()
    }

    /// Subscribe to durable state changes.
    pub fn subscribe(&self) -> watch::Receiver<Arc<PlatformAccountSnapshot>> {
        self.0.clone()
    }
}

impl Service for PlatformAccountView {
    const NAME: &'static str = "codeagent.identity.platform_account_view.v1";
}
