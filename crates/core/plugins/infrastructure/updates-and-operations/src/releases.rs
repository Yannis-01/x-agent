use crate::release_install::ReleaseLock;
use agent_runtime_activity::DetachedWrites;
use cordis_plugin_sdk::GenerationCancellation;
use futures_util::{FutureExt, StreamExt, future::BoxFuture, stream::BoxStream};
use identity_and_credentials_contracts::identity::AuthenticatedUserProfile;
use identity_and_credentials_contracts::services::{
    AuthenticatedUserProfileService, AuthenticatedUserProfileSnapshot,
};
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    io,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    sync::{Mutex, MutexGuard, mpsc, watch},
    task::JoinHandle,
};
use updates_and_operations_contracts::service::UpdateFacade;
use updates_and_operations_contracts::updates::{
    AccessResult, ApplyInput, DownloadFrame, DownloadInput, InstallInput, InstallResult,
    PrepareFrame, ReleasePackage, TransferEvent, UpdateError, UpdateInfo, UpdateKind, UpdateOffer,
};
use url::Url;

use backend::ForceRule;
pub(crate) use backend::{ReleaseBackend, valid_url};
pub(crate) use download::{DownloadedFormat, RemoteRelease, legacy_installer_kind};
use online::OnlineUpdates;
use policy::{
    forced_target_is_current, latest_authorized_version, legacy_installer_fallback, ordinary_offer,
    rollback_package, silent_offer, silent_rebuild, supports_silent, within_authorized_version,
};
pub(crate) use policy::{matches_platform, same_commit};

mod backend;
mod download;
mod online;
mod policy;
mod scheduler;
pub use online::OnlineUpdateConfig;

const OFFER_TTL: Duration = Duration::from_secs(600);

struct CachedOffer {
    checked_at: Instant,
    offer: Option<UpdateOffer>,
}

impl CachedOffer {
    fn new(offer: Option<UpdateOffer>) -> Self {
        Self {
            checked_at: Instant::now(),
            offer,
        }
    }
}

struct StartupForceRule {
    checked_at: Instant,
    result: Result<Option<ForceRule>, UpdateError>,
}

#[derive(Default)]
struct OfferState {
    profile_revision: u64,
    selected: Option<CachedOffer>,
    startup_rule: Option<StartupForceRule>,
    force_checked: bool,
}

struct SelectedOffer {
    offer: UpdateOffer,
    profile: AuthenticatedUserProfileSnapshot,
}

#[derive(Clone)]
pub struct ReleaseQueryConfig {
    pub version: String,
    pub commit_id: Option<String>,
    pub build_time: Option<String>,
    pub package_type: String,
    pub client_type: String,
    pub disable_update: bool,
    pub force_endpoint: Option<Url>,
    pub latest_endpoint: Option<Url>,
    pub access_endpoint: Option<Url>,
    pub online: Option<OnlineUpdateConfig>,
}

#[derive(Clone)]
pub(crate) struct ReleaseQueryRuntime {
    config: Arc<ReleaseQueryConfig>,
    transport: ReleaseBackend,
    generation: GenerationCancellation,
    shutdown: watch::Receiver<bool>,
    restart: watch::Sender<bool>,
    activity: DetachedWrites,
    online: Option<Arc<OnlineUpdates>>,
    offers: Arc<Mutex<OfferState>>,
    profile_source: Option<Arc<AuthenticatedUserProfileService>>,
    offer_scope: Option<[u8; 16]>,
}

#[derive(Clone, Copy)]
enum OfferMode {
    User { include_rebuild: bool },
    Silent,
}

impl ReleaseQueryRuntime {
    pub(crate) fn new(
        config: ReleaseQueryConfig,
        generation: GenerationCancellation,
        shutdown: watch::Receiver<bool>,
        restart: watch::Sender<bool>,
        profile_source: Option<Arc<AuthenticatedUserProfileService>>,
    ) -> io::Result<Self> {
        if [
            &config.force_endpoint,
            &config.latest_endpoint,
            &config.access_endpoint,
        ]
        .into_iter()
        .flatten()
        .any(|endpoint| !backend::valid_url(endpoint))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "release endpoints must use HTTPS or literal loopback HTTP",
            ));
        }
        let online = config
            .online
            .as_ref()
            .map(OnlineUpdates::new)
            .transpose()?
            .map(Arc::new);
        let offer_scope = if profile_source.is_some() {
            let mut scope = [0; 16];
            getrandom::fill(&mut scope)
                .map_err(|_| io::Error::other("could not generate update offer scope"))?;
            Some(scope)
        } else {
            None
        };
        Ok(Self {
            transport: ReleaseBackend::new()?,
            config: Arc::new(config),
            generation,
            shutdown,
            restart,
            activity: DetachedWrites::default(),
            online,
            offers: Arc::new(Mutex::default()),
            profile_source,
            offer_scope,
        })
    }

    pub(crate) async fn drain(&self, scheduler: Option<JoinHandle<()>>) -> io::Result<()> {
        self.activity.close_and_drain().await;
        if let Some(scheduler) = scheduler {
            scheduler.await.map_err(io::Error::other)?;
        }
        Ok(())
    }

    fn stopping(&self) -> bool {
        self.generation.is_cancelled()
            || *self.shutdown.borrow()
            || self.shutdown.has_changed().is_err()
    }

    async fn stopped(&self) {
        let mut shutdown = self.shutdown.clone();
        tokio::select! {
            () = self.generation.cancelled() => {}
            _ = shutdown.wait_for(|stopped| *stopped) => {}
        }
    }

    fn empty_check(&self) -> UpdateInfo {
        UpdateInfo {
            current_version: self.config.version.clone(),
            offer: None,
            offer_id: None,
            disabled_at: None,
            staged_version: None,
            staged_commit_id: None,
            staged_sha256: None,
            force_update_cleared: false,
            background_preparation: false,
            silent_update_failed: false,
        }
    }

    fn profile_snapshot(&self) -> AuthenticatedUserProfileSnapshot {
        self.profile_source
            .as_ref()
            .map_or_else(Default::default, |source| source.snapshot())
    }

    fn ensure_profile(
        &self,
        profile: &AuthenticatedUserProfileSnapshot,
    ) -> Result<(), UpdateError> {
        if self.profile_snapshot().revision != profile.revision {
            return Err(UpdateError::OfferChanged);
        }
        Ok(())
    }

    async fn offers_for(
        &self,
        profile: &AuthenticatedUserProfileSnapshot,
        held: Option<&Arc<ReleaseLock>>,
    ) -> Result<MutexGuard<'_, OfferState>, UpdateError> {
        let mut offers = self.offers.lock().await;
        self.ensure_profile(profile)?;
        if offers.profile_revision != profile.revision {
            if let Some(online) = &self.online {
                online.retire_profile(offers.profile_revision, held).await?;
            }
            *offers = OfferState {
                profile_revision: profile.revision,
                ..OfferState::default()
            };
            if let Some(online) = &self.online {
                online.observe_force(None, false, held).await?;
            }
            self.ensure_profile(profile)?;
        }
        if let Some(online) = &self.online {
            online.observe_profile(profile.revision).await;
        }
        Ok(offers)
    }

    async fn while_profile_current<T>(
        &self,
        profile: &AuthenticatedUserProfileSnapshot,
        held: Option<&Arc<ReleaseLock>>,
        action: impl Future<Output = T>,
    ) -> Result<T, UpdateError> {
        let Some(source) = &self.profile_source else {
            return Ok(action.await);
        };
        let mut changes = source.subscribe();
        tokio::select! {
            biased;
            _ = changes.wait_for(|current| current.revision != profile.revision) => true,
            result = action => {
                self.ensure_profile(profile)?;
                return Ok(result);
            }
        };
        if let Some(online) = &self.online {
            online.retire_profile(profile.revision, held).await?;
        }
        Err(UpdateError::OfferChanged)
    }

    async fn query_offer(
        &self,
        mode: Option<OfferMode>,
        operation: Option<&Arc<ReleaseLock>>,
        cached: &mut Option<CachedOffer>,
        force: Result<Option<ForceRule>, UpdateError>,
        profile: &AuthenticatedUserProfileSnapshot,
    ) -> Result<UpdateInfo, UpdateError> {
        self.ensure_profile(profile)?;
        let mut check = self.empty_check();
        let rule = force.as_ref().ok().and_then(Option::as_ref);
        check.disabled_at = rule.and_then(|rule| rule.disabled_at(SystemTime::now()));
        let decision = rule
            .map(|rule| rule.selection(&self.config))
            .unwrap_or_default();
        check.force_update_cleared = decision.cleared;
        if check.force_update_cleared
            && cached.as_ref().is_some_and(|cached| {
                cached
                    .offer
                    .as_ref()
                    .is_some_and(|offer| offer.kind == UpdateKind::Forced)
            })
        {
            *cached = None;
        }
        let directed = decision.target;
        if let Some(online) = &self.online {
            if force.is_ok() {
                online
                    .observe_force(directed.as_ref(), check.force_update_cleared, operation)
                    .await?;
                self.ensure_profile(profile)?;
            }
            let state = online.status()?;
            if let Some(version) = state.staged_version() {
                check.staged_commit_id = state.staged_commit_id().map(str::to_owned);
                check.staged_sha256 = state.staged_sha256();
                check.staged_version = match &directed {
                    Some(package) => online.reconcile_forced_stage(
                        package,
                        &state,
                        operation.map(Arc::as_ref),
                    )?,
                    None => Some(version.to_owned()),
                };
                if check.staged_version.is_some() {
                    *cached = Some(CachedOffer::new(None));
                    return Ok(check);
                }
            }
        }
        if let Some(package) = directed {
            if !forced_target_is_current(&package, &self.config) {
                check.offer = Some(UpdateOffer {
                    kind: UpdateKind::Forced,
                    package,
                });
            }
            *cached = Some(CachedOffer::new(check.offer.clone()));
            return Ok(check);
        }
        let Some(mode) = mode else {
            return match force {
                Err(error) => Err(error),
                Ok(_) => Ok(check),
            };
        };
        if matches!(mode, OfferMode::Silent)
            && rule.is_some_and(|rule| rule.disable_deadline().is_some())
        {
            return Ok(check);
        }
        if self.config.disable_update {
            return match force {
                Err(UpdateError::Timeout) => Err(UpdateError::Timeout),
                _ => Ok(check),
            };
        }
        let latest = self
            .while_profile_current(
                profile,
                None,
                self.transport
                    .latest(&self.config, profile.profile.as_deref()),
            )
            .await?;
        match (latest, force) {
            (Ok(Some(packages)), _) => {
                check.offer = match mode {
                    OfferMode::User {
                        include_rebuild: false,
                    } => ordinary_offer(packages, &self.config).map(|package| UpdateOffer {
                        kind: UpdateKind::Available,
                        package,
                    }),
                    OfferMode::User {
                        include_rebuild: true,
                    } => silent_rebuild(packages.clone(), &self.config)
                        .map(|package| UpdateOffer {
                            kind: UpdateKind::Forced,
                            package,
                        })
                        .or_else(|| {
                            ordinary_offer(packages, &self.config).map(|package| UpdateOffer {
                                kind: UpdateKind::Available,
                                package,
                            })
                        }),
                    OfferMode::Silent => {
                        silent_offer(packages, &self.config).map(|package| UpdateOffer {
                            kind: UpdateKind::Available,
                            package,
                        })
                    }
                };
                Ok(check)
            }
            (_, _) if check.force_update_cleared || check.disabled_at.is_some() => Ok(check),
            (Err(UpdateError::Timeout), _) | (_, Err(UpdateError::Timeout)) => {
                Err(UpdateError::Timeout)
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
            (Ok(None), Ok(None)) => Err(UpdateError::Unconfigured),
            (Ok(None), Ok(Some(_))) => Ok(check),
        }
    }

    async fn read_force(
        &self,
        profile: &AuthenticatedUserProfileSnapshot,
    ) -> Result<Result<Option<ForceRule>, UpdateError>, UpdateError> {
        self.while_profile_current(
            profile,
            None,
            self.transport
                .force(&self.config, profile.profile.as_deref()),
        )
        .await
    }

    async fn check_startup_force(&self) -> Result<Option<SelectedOffer>, UpdateError> {
        let profile = self.profile_snapshot();
        let mut offers = self.offers_for(&profile, None).await?;
        if offers.force_checked {
            return Ok(offers
                .selected
                .as_ref()
                .filter(|cached| cached.checked_at.elapsed() < OFFER_TTL)
                .and_then(|cached| cached.offer.as_ref())
                .filter(|offer| offer.kind == UpdateKind::Forced)
                .cloned()
                .map(|offer| SelectedOffer { offer, profile }));
        }
        let force = self.read_force(&profile).await?;
        offers.force_checked = true;
        offers.startup_rule = Some(StartupForceRule {
            checked_at: Instant::now(),
            result: force.clone(),
        });
        // Reconcile persisted staging now. The first caller selects an offer from the cached rule.
        let mut decision = None;
        Ok(self
            .query_offer(None, None, &mut decision, force, &profile)
            .await?
            .offer
            .map(|offer| SelectedOffer { offer, profile }))
    }

    async fn user_offer(
        &self,
        operation: Option<&Arc<ReleaseLock>>,
        force_only: bool,
        profile: &AuthenticatedUserProfileSnapshot,
    ) -> Result<UpdateInfo, UpdateError> {
        let mut offers = self.offers_for(profile, operation).await?;
        let startup = offers
            .startup_rule
            .take()
            .filter(|rule| rule.checked_at.elapsed() < OFFER_TTL);
        let force = match startup {
            Some(rule) => rule.result,
            None => self.read_force(profile).await?,
        };
        offers.force_checked = true;
        let suppressed = self
            .online
            .as_ref()
            .and_then(|online| online.install.silent_suppressed().ok());
        let failed = suppressed == Some(true);
        let mut decision = None;

        let mut check = match self
            .query_offer(
                (!force_only).then_some(OfferMode::User {
                    include_rebuild: failed,
                }),
                operation,
                &mut decision,
                force,
                profile,
            )
            .await
        {
            Ok(check) => check,
            Err(UpdateError::Network) if failed => self.empty_check(),
            Err(UpdateError::StateConflict) => {
                offers.selected = None;
                return Err(UpdateError::StateConflict);
            }
            Err(error) => return Err(error),
        };
        self.ensure_profile(profile)?;
        check.background_preparation = suppressed == Some(false)
            && self
                .online
                .as_ref()
                .is_some_and(|online| online.interval.is_some())
            && check.offer.as_ref().is_some_and(|offer| {
                offer.kind == UpdateKind::Forced && supports_silent(&offer.package)
            });
        check.silent_update_failed = failed && check.staged_version.is_none();
        check.offer_id = check
            .offer
            .as_ref()
            .map(|offer| self.offer_id(offer, profile));
        let selected = decision.or_else(|| {
            check
                .offer
                .clone()
                .map(|offer| CachedOffer::new(Some(offer)))
        });
        if !force_only || selected.is_some() {
            offers.selected = selected;
        } else if check.force_update_cleared
            && offers
                .selected
                .as_ref()
                .and_then(|cached| cached.offer.as_ref())
                .is_some_and(|offer| offer.kind == UpdateKind::Forced)
        {
            // A partial lookup may revoke a forced offer without replacing an ordinary one.
            offers.selected = None;
        }
        Ok(check)
    }

    async fn selected_offer(
        &self,
        operation: &Arc<ReleaseLock>,
    ) -> Result<SelectedOffer, UpdateError> {
        let profile = self.profile_snapshot();
        let cached = self
            .offers_for(&profile, Some(operation))
            .await?
            .selected
            .as_ref()
            .filter(|cached| cached.checked_at.elapsed() < OFFER_TTL)
            .map(|cached| cached.offer.clone());
        let offer = match cached {
            Some(offer) => offer,
            None => {
                self.user_offer(Some(operation), false, &profile)
                    .await?
                    .offer
            }
        };
        self.ensure_profile(&profile)?;
        let offer = offer.ok_or(UpdateError::NoOffer)?;
        Ok(SelectedOffer { offer, profile })
    }

    async fn while_running<T>(
        &self,
        action: impl Future<Output = Result<T, UpdateError>>,
    ) -> Result<T, UpdateError> {
        tokio::select! {
            biased;
            () = self.stopped() => Err(UpdateError::Retired),
            result = action => result,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_selected(
        &self,
        online: &OnlineUpdates,
        operation: &Arc<ReleaseLock>,
        selected: &ReleasePackage,
        package: &ReleasePackage,
        profile: &AuthenticatedUserProfileSnapshot,
        progress: impl Fn(u64, Option<u64>),
        forced: bool,
    ) -> Result<InstallResult, UpdateError> {
        online.ensure_current(operation, selected).await?;
        self.ensure_profile(profile)?;
        if let Some(receipt) = online.accepted_build(package)? {
            return Ok(receipt);
        }
        let mut attempt = online
            .begin(operation, selected, profile.revision, forced)
            .await?;
        let download = self
            .while_profile_current(
                profile,
                Some(operation),
                self.while_running(async {
                    tokio::select! {
                        biased;
                        () = attempt.superseded() => Err(UpdateError::OfferChanged),
                        result = online.fetch(&self.transport, package.clone(), None, None, progress) => result,
                    }
                }),
            )
            .await?;
        let result = match download {
            Ok(artifact) => self
                .while_profile_current(
                    profile,
                    Some(operation),
                    online.stage(artifact, &mut attempt),
                )
                .await
                .and_then(|result| result),
            Err(error) => Err(error),
        };
        let result = online.finish(operation, attempt, result).await;
        self.ensure_profile(profile)?;
        online.ensure_current(operation, selected).await?;
        result
    }

    async fn prepare_with_fallback(
        &self,
        online: &OnlineUpdates,
        operation: &Arc<ReleaseLock>,
        package: &ReleasePackage,
        profile: &AuthenticatedUserProfileSnapshot,
        progress: impl Fn(u64, Option<u64>),
        forced: bool,
    ) -> Result<InstallResult, UpdateError> {
        let result = self
            .prepare_selected(
                online, operation, package, package, profile, &progress, forced,
            )
            .await;
        self.prepare_legacy_fallback(
            online, operation, package, profile, result, progress, forced,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_legacy_fallback(
        &self,
        online: &OnlineUpdates,
        operation: &Arc<ReleaseLock>,
        preferred: &ReleasePackage,
        profile: &AuthenticatedUserProfileSnapshot,
        result: Result<InstallResult, UpdateError>,
        progress: impl Fn(u64, Option<u64>),
        forced: bool,
    ) -> Result<InstallResult, UpdateError> {
        if !policy::supports_installer_fallback(&preferred.package_type)
            || !matches!(
                result,
                Err(UpdateError::UnsupportedPackage
                    | UpdateError::DownloadFailed
                    | UpdateError::Network
                    | UpdateError::Timeout
                    | UpdateError::VerifyFailed
                    | UpdateError::StageFailed)
            )
        {
            return result;
        }
        let latest = self
            .while_profile_current(
                profile,
                Some(operation),
                self.while_running(
                    self.transport
                        .latest(&self.config, profile.profile.as_deref()),
                ),
            )
            .await?;
        let Ok(Some(packages)) = latest else {
            return result;
        };
        let Some(installer) = legacy_installer_fallback(packages, &self.config, preferred) else {
            return result;
        };
        agent_telemetry::event!(Info, "preparing legacy installer fallback");
        tracing::info!(target: "codeagent_updates", version = %installer.version, package_type = %installer.package_type, "preparing legacy installer fallback");
        self.prepare_selected(
            online, operation, preferred, &installer, profile, progress, forced,
        )
        .await
    }

    fn stream<T, F, A>(&self, action: F) -> BoxStream<'static, TransferEvent<T>>
    where
        T: Send + 'static,
        F: FnOnce(Self, mpsc::Sender<TransferEvent<T>>) -> A + Send + 'static,
        A: Future<Output = Result<T, UpdateError>> + Send,
    {
        let (sender, receiver) = mpsc::channel(16);
        let runtime = self.clone();
        if let Some(permit) = self.activity.admit().filter(|_| !self.stopping()) {
            tokio::spawn(async move {
                let _permit = permit;
                let result = action(runtime, sender.clone()).await;
                // Progress reserves one slot, so a slow reader cannot prevent task retirement.
                let _ = sender.try_send(TransferEvent::Complete(result));
            });
        } else {
            let _ = sender.try_send(TransferEvent::Complete(Err(UpdateError::Retired)));
        }
        futures_util::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }

    fn update_operations(&self) -> Result<&OnlineUpdates, UpdateError> {
        self.online.as_deref().ok_or(UpdateError::Unconfigured)
    }

    fn offer_id(&self, offer: &UpdateOffer, profile: &AuthenticatedUserProfileSnapshot) -> String {
        let package = &offer.package;
        let identity = serde_json::json!([
            offer.kind == UpdateKind::Forced,
            package.version,
            package.package_type,
            package.download_url,
            package.signature_url,
            package.sha256,
            package.commit_id,
            package.build_time,
            package.tag,
            package.gray_group
        ]);
        let mut hash = Sha256::new();
        if let Some(scope) = self.offer_scope {
            hash.update(scope);
            hash.update(profile.revision.to_be_bytes());
        }
        hash.update(identity.to_string());
        hex::encode(hash.finalize())
    }
}

fn emit_progress<T>(sender: &mpsc::Sender<TransferEvent<T>>, downloaded: u64, total: Option<u64>) {
    if sender.capacity() > 1 {
        let _ = sender.try_send(TransferEvent::Progress { downloaded, total });
    }
}

impl ReleaseQueryConfig {
    pub async fn check_startup_access(&self) -> AccessResult {
        if self
            .access_endpoint
            .as_ref()
            .is_some_and(backend::valid_url)
            && let Ok(transport) = ReleaseBackend::new()
        {
            return version_access(&transport, self, None).await;
        }
        AccessResult::open()
    }
}

async fn version_access(
    transport: &ReleaseBackend,
    config: &ReleaseQueryConfig,
    profile: Option<&AuthenticatedUserProfile>,
) -> AccessResult {
    match transport.access(config, profile).await {
        Ok(Some(result)) if result.code == 200 => {
            let packages = result
                .data
                .latest_packages
                .map(|packages| packages.into_iter().map(Into::into).collect::<Vec<_>>());
            let authorized = packages
                .as_deref()
                .and_then(|packages| latest_authorized_version(packages, config));
            let accessible = result.data.allowed
                || authorized
                    .is_some_and(|version| within_authorized_version(&config.version, version));
            let required_upgrade_version = if accessible {
                None
            } else {
                result
                    .data
                    .required_upgrade_version
                    .or_else(|| authorized.map(str::to_owned))
            };
            let rollback_package = packages
                .as_deref()
                .zip(required_upgrade_version.as_deref())
                .and_then(|(packages, version)| rollback_package(packages, config, version));
            AccessResult {
                accessible,
                current_version: Some(config.version.clone()),
                denied_reason: (!accessible).then_some(result.data.denied_reason).flatten(),
                required_upgrade_version,
                rollback_package,
                latest_packages: packages,
            }
        }
        _ => AccessResult::open(),
    }
}

impl UpdateFacade for ReleaseQueryRuntime {
    fn check_update(&self) -> BoxFuture<'_, Result<UpdateInfo, UpdateError>> {
        async move {
            let profile = self.profile_snapshot();
            match self
                .while_running(self.user_offer(None, false, &profile))
                .await
            {
                Err(UpdateError::Network) => Ok(self.empty_check()),
                result => result,
            }
        }
        .boxed()
    }

    fn check_forced_update(&self) -> BoxFuture<'_, Result<UpdateInfo, UpdateError>> {
        async move {
            let profile = self.profile_snapshot();
            self.while_running(self.user_offer(None, true, &profile))
                .await
        }
        .boxed()
    }

    fn check_version_access(&self) -> BoxFuture<'_, Result<AccessResult, UpdateError>> {
        self.while_running(async {
            for _ in 0..2 {
                let profile = self.profile_snapshot();
                let query =
                    version_access(&self.transport, &self.config, profile.profile.as_deref());
                if let Ok(result) = self.while_profile_current(&profile, None, query).await {
                    return Ok(result);
                }
            }
            Err(UpdateError::OfferChanged)
        })
        .boxed()
    }

    fn download_update(&self, input: DownloadInput) -> BoxStream<'static, DownloadFrame> {
        self.stream(move |runtime, sender| async move {
            let online = runtime.update_operations()?;
            let operation = online.admit()?;
            let (package, profile, artifact) = runtime
                .while_running(async {
                    let SelectedOffer { offer, profile } =
                        runtime.selected_offer(&operation).await?;
                    let package = offer.package;
                    let requested =
                        Url::parse(&input.url).map_err(|_| UpdateError::InvalidRequest)?;
                    if Url::parse(&package.download_url).ok().as_ref() != Some(&requested) {
                        return Err(UpdateError::InvalidRequest);
                    }
                    let artifact = online
                        .fetch(
                            &runtime.transport,
                            package.clone(),
                            input.sha256.as_deref(),
                            input.dest_path.as_deref(),
                            |done, total| emit_progress(&sender, done, total),
                        )
                        .await?;
                    Ok((package, profile, artifact))
                })
                .await?;
            runtime.ensure_profile(&profile)?;
            online.publish(artifact, package, profile.revision).await
        })
    }

    fn prepare_update(&self) -> BoxStream<'static, PrepareFrame> {
        self.stream(|runtime, sender| async move {
            let online = runtime.update_operations()?;
            let operation = online.admit()?;
            let SelectedOffer { offer, profile } = match runtime
                .while_running(runtime.selected_offer(&operation))
                .await
            {
                Ok(selection) => selection,
                Err(UpdateError::NoOffer) => {
                    return OnlineUpdates::staged_receipt(&online.status()?)
                        .ok_or(UpdateError::NoOffer);
                }
                Err(error) => return Err(error),
            };
            runtime
                .prepare_with_fallback(
                    online,
                    &operation,
                    &offer.package,
                    &profile,
                    |done, total| emit_progress(&sender, done, total),
                    offer.kind == UpdateKind::Forced,
                )
                .await
        })
    }

    fn apply_update(&self, input: ApplyInput) -> BoxStream<'static, PrepareFrame> {
        self.stream(move |runtime, sender| async move {
            let online = runtime.update_operations()?;
            let operation = online.admit()?;
            let SelectedOffer { offer, profile } = runtime
                .while_running(runtime.selected_offer(&operation))
                .await
                .map_err(|error| {
                    if error == UpdateError::NoOffer {
                        UpdateError::OfferChanged
                    } else {
                        error
                    }
                })?;
            if runtime.offer_id(&offer, &profile) != input.offer_id {
                return Err(UpdateError::OfferChanged);
            }
            let receipt = runtime
                .prepare_with_fallback(
                    online,
                    &operation,
                    &offer.package,
                    &profile,
                    |done, total| emit_progress(&sender, done, total),
                    offer.kind == UpdateKind::Forced,
                )
                .await?;
            let receipt = runtime
                .while_profile_current(
                    &profile,
                    Some(&operation),
                    online.request_restart(
                        &operation,
                        &offer.package,
                        profile.revision,
                        offer.kind == UpdateKind::Forced,
                        receipt,
                    ),
                )
                .await??;
            if receipt.should_exit {
                runtime.restart.send_replace(true);
            }
            Ok(receipt)
        })
    }

    fn install_update(
        &self,
        input: InstallInput,
    ) -> BoxFuture<'_, Result<InstallResult, UpdateError>> {
        async move {
            let permit = self
                .activity
                .admit()
                .filter(|_| !self.stopping())
                .ok_or(UpdateError::Retired)?;
            let runtime = self.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let online = runtime.update_operations()?;
                let operation = online.admit()?;
                let (package, profile, artifact, forced) = runtime
                    .while_running(async {
                        let SelectedOffer { offer, profile } =
                            runtime.selected_offer(&operation).await?;
                        let package = offer.package;
                        let artifact = online
                            .take(&input.local_path, &package, profile.revision)
                            .await?;
                        let forced = offer.kind == UpdateKind::Forced;
                        Ok((package, profile, artifact, forced))
                    })
                    .await?;
                runtime.ensure_profile(&profile)?;
                let mut attempt = online
                    .begin(&operation, &package, profile.revision, forced)
                    .await?;
                let result = runtime
                    .while_profile_current(
                        &profile,
                        Some(&operation),
                        online.stage(artifact, &mut attempt),
                    )
                    .await
                    .and_then(|result| result);
                let result = online.finish(&operation, attempt, result).await;
                runtime.ensure_profile(&profile)?;
                let receipt = runtime
                    .prepare_legacy_fallback(
                        online,
                        &operation,
                        &package,
                        &profile,
                        result,
                        |_, _| {},
                        forced,
                    )
                    .await?;
                let receipt = runtime
                    .while_profile_current(
                        &profile,
                        Some(&operation),
                        online.request_restart(
                            &operation,
                            &package,
                            profile.revision,
                            forced,
                            receipt,
                        ),
                    )
                    .await??;
                if receipt.should_exit {
                    runtime.restart.send_replace(true);
                }
                Ok(receipt)
            })
            .await
            .map_err(|_| UpdateError::StageFailed)?
        }
        .boxed()
    }
}
