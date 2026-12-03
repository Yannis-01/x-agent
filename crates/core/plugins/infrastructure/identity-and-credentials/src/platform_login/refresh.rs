//! Shared, version-qualified credential renewal.

use super::{
    PlatformLoginCoordinator, State, StoredSession, bounded, matches_manifest, next, now,
    validate_verified,
};
use cordis_plugin_sdk::ServiceLease;
use identity_and_credentials_contracts::platform_login::{
    LoginError, LoginProviderManifest, LoginScope, LoginSession, RefreshReason, VerifiedLogin,
};
use identity_and_credentials_contracts::services::LoginProviderService;
use tokio::sync::watch;

pub(super) type RefreshKey = (LoginScope, u64, u64);
type RefreshResult = Result<LoginSession, LoginError>;
pub(super) type RefreshReceiver = watch::Receiver<Option<RefreshResult>>;

struct RefreshWork {
    key: RefreshKey,
    epoch: u64,
    current: StoredSession,
    manifest: LoginProviderManifest,
}

impl PlatformLoginCoordinator {
    pub(super) async fn refresh_inner(
        &self,
        scope: &LoginScope,
        _reason: RefreshReason,
    ) -> RefreshResult {
        let mut received = {
            let mut state = self.state.lock().await;
            self.usable_store()?;
            let provider = self.provider()?;
            let generation = provider.generation();
            state.require_provider(generation)?;
            let manifest = provider.call(|service| service.provider().manifest().clone());
            let entry = state
                .index
                .scopes
                .get(scope)
                .ok_or(LoginError::ReauthenticationRequired)?;
            let current = entry
                .session
                .as_ref()
                .ok_or(LoginError::ReauthenticationRequired)?;
            if !matches_manifest(&manifest, &current.snapshot.account.key) {
                return Err(LoginError::ReauthenticationRequired);
            }
            if !manifest.capabilities.refresh {
                return Err(LoginError::UnsupportedOperation);
            }
            let key = (scope.clone(), entry.credential_version, generation);
            if let Some(received) = state.refreshes.get(&key) {
                received.clone()
            } else {
                let work = RefreshWork {
                    key: key.clone(),
                    epoch: entry.epoch,
                    current: current.clone(),
                    manifest,
                };
                let (send, receive) = watch::channel(None);
                state.refreshes.insert(key, receive.clone());
                let coordinator = self.clone();
                // An individual waiter may leave. The bounded worker remains
                // available to other waiters and cannot cross commit fences.
                tokio::spawn(coordinator.renew(work, provider, send));
                receive
            }
        };
        let result = received
            .wait_for(Option::is_some)
            .await
            .map_err(|_| LoginError::ProviderUnavailable)?;
        result.clone().ok_or(LoginError::ProviderUnavailable)?
    }

    async fn renew(
        self,
        work: RefreshWork,
        provider: ServiceLease<LoginProviderService>,
        send: watch::Sender<Option<RefreshResult>>,
    ) {
        let result = bounded(
            provider.call_async(|service| service.provider().refresh(&work.current.credential)),
        )
        .await;
        drop(provider);
        let key = work.key.clone();
        let result = match result {
            Ok(verified)
                if validate_verified(&work.manifest, &verified).is_ok()
                    && verified.account.key == work.current.snapshot.account.key =>
            {
                self.commit_refresh(work, verified).await
            }
            Ok(_) | Err(LoginError::ReauthenticationRequired) => {
                self.invalidate_refresh(work).await
            }
            Err(other) => Err(other),
        };
        let mut state = self.state.lock().await;
        send.send_replace(Some(result));
        state.refreshes.remove(&key);
    }

    async fn commit_refresh(&self, work: RefreshWork, verified: VerifiedLogin) -> RefreshResult {
        self.storage_transition(move |coordinator, state| {
            verify_refresh(state, &work)?;
            if verified.expires_at <= now()? {
                coordinator.commit_refresh_invalidation(state, &work.key.0)?;
                return Err(LoginError::ReauthenticationRequired);
            }
            let mut index = state.index.clone();
            let entry = index
                .scopes
                .get_mut(&work.key.0)
                .ok_or(LoginError::StaleResult)?;
            entry.credential_version = next(entry.credential_version)?;
            let snapshot = LoginSession {
                account: verified.account,
                expires_at: verified.expires_at,
                login_version: entry.login_version,
                credential_version: entry.credential_version,
            };
            entry.session = Some(StoredSession {
                snapshot: snapshot.clone(),
                credential: verified.credential,
            });
            coordinator.seal(&mut index)?;
            coordinator.publish(state, index);
            Ok(snapshot)
        })
        .await
    }

    async fn invalidate_refresh(&self, work: RefreshWork) -> RefreshResult {
        self.storage_transition(move |coordinator, state| {
            verify_refresh(state, &work)?;
            coordinator.commit_refresh_invalidation(state, &work.key.0)
        })
        .await?;
        Err(LoginError::ReauthenticationRequired)
    }

    fn commit_refresh_invalidation(
        &self,
        state: &mut State,
        scope: &LoginScope,
    ) -> Result<(), LoginError> {
        let mut index = state.index.clone();
        let entry = index.scopes.get_mut(scope).ok_or(LoginError::StaleResult)?;
        // The refresh result only invalidates its own session. A pending login
        // in the same scope keeps the epoch until it commits independently.
        entry.session = None;
        self.seal(&mut index)?;
        self.publish(state, index);
        Ok(())
    }
}

fn verify_refresh(state: &State, work: &RefreshWork) -> Result<(), LoginError> {
    let (scope, version, generation) = &work.key;
    state
        .require_provider(*generation)
        .map_err(|_| LoginError::StaleResult)?;
    let current = state
        .index
        .scopes
        .get(scope)
        .ok_or(LoginError::StaleResult)?;
    if current.epoch != work.epoch
        || current.credential_version != *version
        || !current.session.as_ref().is_some_and(|session| {
            session.snapshot.account.key == work.current.snapshot.account.key
        })
    {
        return Err(LoginError::StaleResult);
    }
    Ok(())
}
