//! Platform login state, independent of the selected provider implementation.

mod attempts;
mod refresh;
mod store;

use crate::LoginProviderService;
use attempts::{AttemptBinding, Attempts, PollClaim};
use configuration_and_feature_flags_contracts::config::{PlatformLoginMode, PlatformLoginProfile};
use cordis_plugin_sdk::{GenerationCancellation, ServiceLease};
use identity_and_credentials_contracts::platform_login::{
    AttemptId, LoginCaller, LoginError, LoginProgress, LoginProviderManifest, LoginScope,
    LoginSession, LoginStatus, LoginTerminal, LogoutOutcome, PlatformAccountKey,
    PlatformLoginStorageKey, ProviderBegin, ProviderPoll, RefreshReason, RemoteRevocation,
    VerifiedLogin,
};
use identity_and_credentials_contracts::services::{
    LoginFuture, PlatformAccountSnapshot, PlatformAccountView, PlatformLoginBackend,
    PlatformLoginService,
};
use std::{
    collections::BTreeMap,
    fs::File,
    future::Future,
    io,
    path::Path,
    sync::{Arc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use store::{Index, MAX_SCOPES, ScopeEntry, Store, StoredSession, random_bytes};
use tokio::sync::{Mutex, watch};

const PROVIDER_TIMEOUT: Duration = Duration::from_secs(15);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) type ProviderLookup =
    dyn Fn() -> Result<ServiceLease<LoginProviderService>, LoginError> + Send + Sync;

#[derive(Clone)]
pub(crate) struct PlatformLoginCoordinator {
    state: Arc<Mutex<State>>,
    store: Result<Arc<Store>, LoginError>,
    expected_provider_id: Option<Arc<str>>,
    profile: watch::Sender<Arc<PlatformAccountSnapshot>>,
    lookup: Arc<ProviderLookup>,
    cancellation: GenerationCancellation,
    instance_lock: Weak<File>,
}

struct State {
    index: Index,
    attempts: Attempts,
    retired_through: u64,
    refreshes: BTreeMap<refresh::RefreshKey, refresh::RefreshReceiver>,
}

impl PlatformLoginCoordinator {
    pub(crate) fn open(
        directory: &Path,
        lookup: Arc<ProviderLookup>,
        cancellation: GenerationCancellation,
        instance_lock: Arc<File>,
        key: Option<Arc<PlatformLoginStorageKey>>,
        policy: &PlatformLoginProfile,
    ) -> Result<Arc<Self>, LoginError> {
        let (store, index) = match Store::open(directory, key) {
            Ok((store, index)) => (Ok(Arc::new(store)), index),
            Err(error) if policy.mode == PlatformLoginMode::Optional => {
                (Err(error), Index::default())
            }
            Err(error) => return Err(error),
        };
        let expected_provider_id = policy.expected_provider_id.as_deref();
        let snapshot = index.public_snapshot(|session| {
            matches_account_binding(&session.account.key, expected_provider_id, None)
        });
        let profile = watch::channel(Arc::new(snapshot)).0;
        Ok(Arc::new(Self {
            state: Arc::new(Mutex::new(State {
                index,
                attempts: Attempts::default(),
                retired_through: 0,
                refreshes: BTreeMap::new(),
            })),
            store,
            expected_provider_id: expected_provider_id.map(Arc::from),
            profile,
            lookup,
            cancellation,
            instance_lock: Arc::downgrade(&instance_lock),
        }))
    }

    pub(crate) fn service(self: &Arc<Self>) -> PlatformLoginService {
        PlatformLoginService::new(self.clone())
    }

    pub(crate) fn view(self: &Arc<Self>) -> PlatformAccountView {
        PlatformAccountView::new(self.profile.subscribe())
    }

    pub(crate) async fn change_provider<T>(
        &self,
        generation: Option<u64>,
        change: impl Future<Output = io::Result<T>>,
    ) -> io::Result<T> {
        let mut state = self.state.lock().await;
        self.require_active().map_err(io::Error::other)?;
        let result = change.await?;
        if let Some(generation) = generation {
            state.retire(generation);
        }
        self.publish_snapshot(&state);
        Ok(result)
    }

    fn require_active(&self) -> Result<(), LoginError> {
        (!self.cancellation.is_cancelled())
            .then_some(())
            .ok_or(LoginError::ProviderUnavailable)
    }

    fn usable_store(&self) -> Result<&Store, LoginError> {
        self.require_active()?;
        let store = self.store.as_deref().map_err(|error| *error)?;
        store.require_confirmed()?;
        Ok(store)
    }

    fn provider(&self) -> Result<ServiceLease<LoginProviderService>, LoginError> {
        self.require_active()?;
        (self.lookup)().map_err(|_| LoginError::ProviderUnavailable)
    }

    async fn begin_inner(
        &self,
        caller: &LoginCaller,
        scope: &LoginScope,
    ) -> Result<LoginProgress, LoginError> {
        let ((attempt, _begin_owner), generation, manifest, provider) = {
            let mut state = self.state.lock().await;
            self.usable_store()?;
            let provider = self.provider()?;
            let generation = provider.generation();
            state.require_provider(generation)?;
            let manifest = provider.call(|service| service.provider().manifest().clone());
            let entry = state.index.scopes.get(scope);
            let binding = AttemptBinding {
                owner: caller.clone(),
                scope: scope.clone(),
                generation,
                epoch: entry.map_or(0, |entry| entry.epoch),
                login_version: entry.map_or(0, |entry| entry.login_version),
            };
            (
                state.attempts.start(binding)?,
                generation,
                manifest,
                provider,
            )
        };
        let result = bounded(provider.call_async(|service| service.provider().begin(scope))).await;
        drop(provider);
        match result? {
            ProviderBegin::Pending {
                attempt: remote,
                interaction,
            } => {
                let mut state = self.state.lock().await;
                self.require_active()?;
                state.verify_attempt(&attempt, generation)?;
                state
                    .attempts
                    .live(&attempt)?
                    .waiting(attempt, remote, interaction)
            }
            ProviderBegin::Authenticated(verified) => {
                self.commit_login(attempt, generation, manifest, verified)
                    .await
            }
            ProviderBegin::Terminal(terminal) => {
                self.record_terminal(attempt, generation, terminal).await
            }
        }
    }

    async fn poll_inner(
        &self,
        caller: &LoginCaller,
        scope: &LoginScope,
        id: &AttemptId,
    ) -> Result<LoginProgress, LoginError> {
        let (generation, claim) = {
            let mut state = self.state.lock().await;
            self.usable_store()?;
            let attempt = state.attempts.lookup_for_caller(caller, scope, id)?;
            (attempt.binding.generation, attempt.poll(*id)?)
        };
        let remote = match claim {
            PollClaim::Local(progress) => return Ok(progress),
            PollClaim::Remote(remote) => remote,
        };
        let provider = self.provider()?;
        if provider.generation() != generation {
            return Err(LoginError::StaleResult);
        }
        let manifest = provider.call(|service| service.provider().manifest().clone());
        let result =
            bounded(provider.call_async(|service| service.provider().poll(&remote.remote))).await;
        drop(provider);
        let progress = match result? {
            ProviderPoll::Pending { retry_after } => {
                let mut state = self.state.lock().await;
                self.require_active()?;
                state.verify_attempt(id, generation)?;
                state.attempts.live(id)?.waiting_again(*id, retry_after)
            }
            ProviderPoll::Authenticated(verified) => {
                self.commit_login(*id, generation, manifest, verified).await
            }
            ProviderPoll::Terminal(terminal) => {
                self.record_terminal(*id, generation, terminal).await
            }
        };
        drop(remote);
        progress
    }

    async fn cancel_inner(
        &self,
        caller: &LoginCaller,
        scope: &LoginScope,
        id: &AttemptId,
    ) -> Result<LoginProgress, LoginError> {
        let (generation, progress, remote) = {
            let mut state = self.state.lock().await;
            self.usable_store()?;
            let attempt = state.attempts.lookup_for_caller(caller, scope, id)?;
            let (progress, remote) = attempt.cancel()?;
            (attempt.binding.generation, progress, remote)
        };
        if let Some(remote) = remote
            && let Ok(provider) = self.provider()
            && provider.generation() == generation
        {
            let _ = tokio::time::timeout(
                CLEANUP_TIMEOUT,
                provider.call_async(|service| service.provider().cancel(&remote)),
            )
            .await;
        }
        Ok(progress)
    }

    async fn record_terminal(
        &self,
        attempt: AttemptId,
        generation: u64,
        terminal: LoginTerminal,
    ) -> Result<LoginProgress, LoginError> {
        let mut state = self.state.lock().await;
        self.require_active()?;
        state.verify_attempt(&attempt, generation)?;
        let progress = LoginProgress::Terminal(terminal);
        state.attempts.live(&attempt)?.complete(progress.clone());
        Ok(progress)
    }

    async fn commit_login(
        &self,
        attempt: AttemptId,
        generation: u64,
        manifest: LoginProviderManifest,
        verified: VerifiedLogin,
    ) -> Result<LoginProgress, LoginError> {
        validate_verified(&manifest, &verified)?;
        self.storage_transition(move |coordinator, state| {
            let binding = state.verify_attempt(&attempt, generation)?;
            if verified.expires_at <= now()? {
                return Err(LoginError::ReauthenticationRequired);
            }
            let mut index = state.index.clone();
            let entry = state.admit_scope(&mut index, binding.scope)?;
            entry.epoch = next(entry.epoch)?;
            entry.login_version = next(entry.login_version)?;
            entry.credential_version = next(entry.credential_version)?;
            let snapshot = LoginSession {
                account: verified.account,
                expires_at: verified.expires_at,
                login_version: entry.login_version,
                credential_version: entry.credential_version,
            };
            let progress = LoginProgress::Authenticated(snapshot.clone());
            entry.session = Some(StoredSession {
                snapshot,
                credential: verified.credential,
            });
            // Take the already verified attempt before the durable point so an
            // expiry while the disk write runs cannot discard a committed result.
            let ongoing = state.attempts.live(&attempt)?;
            coordinator.seal(&mut index)?;
            ongoing.complete(progress.clone());
            coordinator.publish(state, index);
            Ok(progress)
        })
        .await
    }

    async fn status_inner(&self, scope: &LoginScope) -> Result<LoginStatus, LoginError> {
        let state = self.state.lock().await;
        self.usable_store()?;
        let manifest = self.current_manifest(&state);
        let now = now()?;
        let session = state
            .index
            .scopes
            .get(scope)
            .and_then(|entry| entry.session.as_ref())
            .filter(|session| {
                session.snapshot.expires_at > now
                    && self.matches_binding(&session.snapshot, manifest.as_ref())
            })
            .map(|session| session.snapshot.clone());
        Ok(LoginStatus {
            provider_available: manifest.is_some(),
            session,
        })
    }

    async fn logout_inner(&self, scope: &LoginScope) -> Result<LogoutOutcome, LoginError> {
        let scope = scope.clone();
        let previous = self
            .storage_transition(move |coordinator, state| {
                let Some(current) = state.index.scopes.get(&scope) else {
                    state.attempts.cancel_scope(&scope);
                    return Ok(None);
                };
                if current.session.is_none() {
                    state.attempts.cancel_scope(&scope);
                    return Ok(None);
                }
                let mut index = state.index.clone();
                let entry = index.scopes.get_mut(&scope).ok_or(LoginError::Storage)?;
                entry.epoch = next(entry.epoch)?;
                let previous = entry.session.take();
                coordinator.seal(&mut index)?;
                state.attempts.cancel_scope(&scope);
                coordinator.publish(state, index);
                Ok(previous)
            })
            .await?;
        let Some(previous) = previous else {
            return Ok(LogoutOutcome {
                had_session: false,
                remote: RemoteRevocation::Skipped,
            });
        };
        let remote = self.revoke(&previous).await;
        Ok(LogoutOutcome {
            had_session: true,
            remote,
        })
    }

    async fn revoke(&self, previous: &StoredSession) -> RemoteRevocation {
        let Ok(provider) = self.provider() else {
            return RemoteRevocation::Unconfirmed;
        };
        let manifest = provider.call(|service| service.provider().manifest().clone());
        if !matches_manifest(&manifest, &previous.snapshot.account.key) {
            return RemoteRevocation::Unconfirmed;
        }
        if !manifest.capabilities.revoke {
            return RemoteRevocation::Skipped;
        }
        match tokio::time::timeout(
            CLEANUP_TIMEOUT,
            provider.call_async(|service| service.provider().revoke(&previous.credential)),
        )
        .await
        {
            Ok(Ok(())) => RemoteRevocation::Revoked,
            _ => RemoteRevocation::Unconfirmed,
        }
    }

    async fn storage_transition<T: Send + 'static>(
        &self,
        transition: impl FnOnce(&Self, &mut State) -> Result<T, LoginError> + Send + 'static,
    ) -> Result<T, LoginError> {
        let coordinator = self.clone();
        let mut state = self.state.clone().lock_owned().await;
        self.usable_store()?;
        let lock = self
            .instance_lock
            .upgrade()
            .ok_or(LoginError::ProviderUnavailable)?;
        tokio::task::spawn_blocking(move || {
            // The retained instance lock outlives detached blocking work.
            let _instance_lock = lock;
            coordinator.require_active()?;
            transition(&coordinator, &mut state)
        })
        .await
        .map_err(|_| LoginError::Storage)?
    }

    fn seal(&self, index: &mut Index) -> Result<(), LoginError> {
        index.operation = random_bytes()?;
        let store = self.usable_store()?;
        let result = store.commit(index, || self.require_active());
        if result.is_err() && store.require_confirmed().is_err() {
            self.publish_account_snapshot(PlatformAccountSnapshot::default());
        }
        result
    }

    fn publish(&self, state: &mut State, index: Index) {
        state.index = index;
        self.publish_snapshot(state);
    }

    fn current_manifest(&self, state: &State) -> Option<LoginProviderManifest> {
        let provider = self.provider().ok()?;
        state.require_provider(provider.generation()).ok()?;
        Some(provider.call(|service| service.provider().manifest().clone()))
    }

    fn matches_binding(
        &self,
        session: &LoginSession,
        manifest: Option<&LoginProviderManifest>,
    ) -> bool {
        matches_account_binding(
            &session.account.key,
            self.expected_provider_id.as_deref(),
            manifest,
        )
    }

    fn publish_snapshot(&self, state: &State) {
        let snapshot = match self.store.as_deref() {
            Ok(store) if store.require_confirmed().is_ok() => {
                let manifest = self.current_manifest(state);
                state
                    .index
                    .public_snapshot(|session| self.matches_binding(session, manifest.as_ref()))
            }
            _ => PlatformAccountSnapshot::default(),
        };
        self.publish_account_snapshot(snapshot);
    }

    fn publish_account_snapshot(&self, snapshot: PlatformAccountSnapshot) {
        self.profile.send_if_modified(|previous| {
            if previous.as_ref() == &snapshot {
                return false;
            }
            *previous = Arc::new(snapshot);
            true
        });
    }
}

impl State {
    fn admit_scope<'a>(
        &self,
        index: &'a mut Index,
        scope: LoginScope,
    ) -> Result<&'a mut ScopeEntry, LoginError> {
        if index.scopes.len() < MAX_SCOPES || index.scopes.contains_key(&scope) {
            return Ok(index.scopes.entry(scope).or_default());
        }
        let now = now()?;
        let idle = index
            .scopes
            .iter()
            .filter(|(id, entry)| {
                entry
                    .session
                    .as_ref()
                    .is_none_or(|s| s.snapshot.expires_at <= now)
                    && !self.attempts.has_live_attempt(id)
                    && !self.refreshes.keys().any(|(scope, _, _)| scope == *id)
            })
            // Prefer a signed-out entry to a credential that can still be refreshed.
            .min_by_key(|(_, entry)| entry.session.is_some())
            .map(|(id, _)| id.clone())
            .ok_or(LoginError::Storage)?;
        // Carry the highest retired version into the replacement. Even after
        // a scope is evicted and later recreated, an old refresh cannot match it.
        let floor = index.scopes.values().fold(0, |highest, entry| {
            highest
                .max(entry.epoch)
                .max(entry.login_version)
                .max(entry.credential_version)
        });
        index.scopes.remove(&idle);
        Ok(index.scopes.entry(scope).or_insert(ScopeEntry {
            epoch: floor,
            login_version: floor,
            credential_version: floor,
            session: None,
        }))
    }

    fn retire(&mut self, generation: u64) {
        self.retired_through = self.retired_through.max(generation);
        self.attempts.retire_through(generation);
    }

    fn require_provider(&self, generation: u64) -> Result<(), LoginError> {
        (generation > self.retired_through)
            .then_some(())
            .ok_or(LoginError::ProviderUnavailable)
    }

    fn verify_attempt(
        &mut self,
        attempt: &AttemptId,
        generation: u64,
    ) -> Result<AttemptBinding, LoginError> {
        self.require_provider(generation)
            .map_err(|_| LoginError::StaleResult)?;
        let binding = self.attempts.live(attempt)?.binding.clone();
        let entry = self.index.scopes.get(&binding.scope);
        if binding.generation != generation
            || binding.epoch != entry.map_or(0, |entry| entry.epoch)
            || binding.login_version != entry.map_or(0, |entry| entry.login_version)
        {
            return Err(LoginError::StaleResult);
        }
        Ok(binding)
    }
}

impl PlatformLoginBackend for PlatformLoginCoordinator {
    fn begin<'a>(
        &'a self,
        caller: &'a LoginCaller,
        scope: &'a LoginScope,
    ) -> LoginFuture<'a, LoginProgress> {
        Box::pin(self.begin_inner(caller, scope))
    }

    fn poll<'a>(
        &'a self,
        caller: &'a LoginCaller,
        scope: &'a LoginScope,
        id: &'a AttemptId,
    ) -> LoginFuture<'a, LoginProgress> {
        Box::pin(self.poll_inner(caller, scope, id))
    }

    fn cancel<'a>(
        &'a self,
        caller: &'a LoginCaller,
        scope: &'a LoginScope,
        id: &'a AttemptId,
    ) -> LoginFuture<'a, LoginProgress> {
        Box::pin(self.cancel_inner(caller, scope, id))
    }

    fn status<'a>(&'a self, scope: &'a LoginScope) -> LoginFuture<'a, LoginStatus> {
        Box::pin(self.status_inner(scope))
    }

    fn refresh<'a>(
        &'a self,
        scope: &'a LoginScope,
        reason: RefreshReason,
    ) -> LoginFuture<'a, LoginSession> {
        Box::pin(self.refresh_inner(scope, reason))
    }

    fn logout<'a>(&'a self, scope: &'a LoginScope) -> LoginFuture<'a, LogoutOutcome> {
        Box::pin(self.logout_inner(scope))
    }
}

async fn bounded<T>(
    operation: impl Future<Output = Result<T, LoginError>>,
) -> Result<T, LoginError> {
    tokio::time::timeout(PROVIDER_TIMEOUT, operation)
        .await
        .map_err(|_| LoginError::ProviderUnavailable)?
}

fn now() -> Result<u64, LoginError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| LoginError::Storage)
}

fn next(value: u64) -> Result<u64, LoginError> {
    value.checked_add(1).ok_or(LoginError::Storage)
}

fn matches_manifest(manifest: &LoginProviderManifest, key: &PlatformAccountKey) -> bool {
    key.provider_id == manifest.provider_id && key.authority == manifest.authority
}

fn matches_account_binding(
    key: &PlatformAccountKey,
    expected_provider_id: Option<&str>,
    manifest: Option<&LoginProviderManifest>,
) -> bool {
    expected_provider_id.is_none_or(|expected| key.provider_id == expected)
        && manifest.is_none_or(|manifest| matches_manifest(manifest, key))
}

fn validate_verified(
    manifest: &LoginProviderManifest,
    verified: &VerifiedLogin,
) -> Result<(), LoginError> {
    let key = &verified.account.key;
    let account = &verified.account;
    let invalid = |value: &str, limit| {
        value.is_empty() || value.len() > limit || value.chars().any(char::is_control)
    };
    if !matches_manifest(manifest, key)
        || invalid(&key.provider_id, 128)
        || invalid(&key.authority, 2_048)
        || invalid(&key.domain, 512)
        || invalid(&key.subject, 512)
        || account
            .display_name
            .as_deref()
            .is_some_and(|value| invalid(value, 512))
        || account
            .avatar_url
            .as_deref()
            .is_some_and(|value| invalid(value, 2_048))
        || account
            .email
            .as_deref()
            .is_some_and(|value| invalid(value, 320))
    {
        return Err(LoginError::InvalidInput);
    }
    Ok(())
}
