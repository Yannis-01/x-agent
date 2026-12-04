use codeagent_plugin_identity_and_credentials::{
    Factory, LoginProviderLease, LoginProviderPlugin, LoginProviderPluginConfig,
    LoginProviderService, PlatformLoginCommandBinding, PlatformLoginControl, PlatformLoginPlugin,
    PlatformLoginPluginConfig,
};
use cordis_plugin_sdk::{Context, FiberHandle, FiberState, Runtime, sdk::ServiceSlot};
use identity_and_credentials_contracts::platform_login::{
    LOGIN_PROVIDER_API_MAJOR, LoginCaller, LoginError, LoginInteraction, LoginProgress,
    LoginProviderCapabilities, LoginProviderManifest, LoginProviderReadiness, LoginScope,
    LoginSecret, LoginTerminal, PlatformAccount, PlatformAccountKey, PlatformLoginStorageKey,
    ProviderBegin, ProviderPoll, RefreshReason, RemoteRevocation, VerifiedLogin,
    local_command::{
        PlatformLoginCommand, PlatformLoginCommandResult, PlatformLoginOutcome, PlatformLoginPrompt,
    },
};
use identity_and_credentials_contracts::services::{
    AuthenticatedUserProfile, AuthenticatedUserProfilePublisher, LoginFuture, LoginProvider,
    PlatformAccountView, PlatformLoginService,
};
use std::{
    collections::VecDeque,
    fs::{self, File},
    path::Path,
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, mpsc, oneshot, watch};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const PROVIDER_POLL_INTERVAL: Duration = Duration::from_secs(1);

struct Gate {
    entering: Notify,
    release: Notify,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entering: Notify::new(),
            release: Notify::new(),
        })
    }

    async fn wait(&self) {
        self.entering.notify_one();
        self.release.notified().await;
    }
}

enum Step {
    Unavailable,
    Immediate(&'static str, &'static str),
    Held(&'static str, &'static str, Arc<Gate>),
    Pending,
}

enum PollStep {
    Pending,
    Held(&'static str, &'static str, Arc<Gate>),
}

struct FakeProvider {
    manifest: LoginProviderManifest,
    session_lifetime_seconds: u64,
    steps: Mutex<VecDeque<Step>>,
    refresh_gate: Option<Arc<Gate>>,
    refresh_candidate_expiry: Option<watch::Sender<Option<u64>>>,
    polls: Mutex<VecDeque<PollStep>>,
    cancelled: Option<mpsc::UnboundedSender<()>>,
    refresh_calls: Arc<AtomicUsize>,
    fail_revoke: bool,
}

impl FakeProvider {
    fn new(id: &str, authority: &str, steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            manifest: LoginProviderManifest {
                api_major: LOGIN_PROVIDER_API_MAJOR,
                provider_id: id.into(),
                authority: authority.into(),
                capabilities: LoginProviderCapabilities {
                    refresh: true,
                    revoke: true,
                },
            },
            steps: Mutex::new(steps.into_iter().collect()),
            session_lifetime_seconds: 600,
            refresh_gate: None,
            refresh_candidate_expiry: None,
            polls: Mutex::new(VecDeque::new()),
            cancelled: None,
            refresh_calls: Arc::new(AtomicUsize::new(0)),
            fail_revoke: false,
        }
    }

    fn verified(&self, name: &str, domain: &str) -> VerifiedLogin {
        VerifiedLogin {
            account: PlatformAccount {
                key: PlatformAccountKey {
                    provider_id: self.manifest.provider_id.clone(),
                    authority: self.manifest.authority.clone(),
                    domain: domain.into(),
                    subject: name.into(),
                },
                display_name: Some(name.into()),
                avatar_url: None,
                email: None,
            },
            credential: LoginSecret::new(format!("fake-opaque-credential-{name}")).unwrap(),
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + self.session_lifetime_seconds,
        }
    }
}

impl LoginProvider for FakeProvider {
    fn manifest(&self) -> &LoginProviderManifest {
        &self.manifest
    }

    fn readiness(&self) -> LoginFuture<'_, LoginProviderReadiness> {
        Box::pin(async { Ok(LoginProviderReadiness::Ready) })
    }

    fn begin<'a>(&'a self, _: &'a LoginScope) -> LoginFuture<'a, ProviderBegin> {
        Box::pin(async move {
            let step = self.steps.lock().unwrap().pop_front().unwrap();
            match step {
                Step::Unavailable => Err(LoginError::ProviderUnavailable),
                Step::Immediate(subject, domain) => {
                    Ok(ProviderBegin::Authenticated(self.verified(subject, domain)))
                }
                Step::Held(subject, domain, gate) => {
                    gate.wait().await;
                    Ok(ProviderBegin::Authenticated(self.verified(subject, domain)))
                }
                Step::Pending => Ok(ProviderBegin::Pending {
                    attempt: LoginSecret::new("synthetic-attempt".into()).unwrap(),
                    interaction: LoginInteraction {
                        verification_url: "https://example.test/verify".into(),
                        user_code: Some("TEST-123".into()),
                        expires_in: Duration::from_secs(300),
                        poll_interval: PROVIDER_POLL_INTERVAL,
                    },
                }),
            }
        })
    }

    fn poll<'a>(&'a self, _: &'a LoginSecret) -> LoginFuture<'a, ProviderPoll> {
        Box::pin(async {
            let step = self.polls.lock().unwrap().pop_front();
            match step.unwrap_or(PollStep::Pending) {
                PollStep::Pending => Ok(ProviderPoll::Pending {
                    retry_after: Duration::from_secs(1),
                }),
                PollStep::Held(subject, domain, gate) => {
                    gate.wait().await;
                    Ok(ProviderPoll::Authenticated(self.verified(subject, domain)))
                }
            }
        })
    }

    fn cancel<'a>(&'a self, _: &'a LoginSecret) -> LoginFuture<'a, ()> {
        Box::pin(async {
            if let Some(cancelled) = &self.cancelled {
                cancelled.send(()).unwrap();
            }
            Ok(())
        })
    }

    fn refresh<'a>(&'a self, _: &'a LoginSecret) -> LoginFuture<'a, VerifiedLogin> {
        Box::pin(async move {
            self.refresh_calls.fetch_add(1, Ordering::Relaxed);
            if let Some(gate) = &self.refresh_gate {
                gate.wait().await;
            }
            let mut candidate = self.verified("A", "domain-a");
            if let Some(expiry) = &self.refresh_candidate_expiry {
                candidate.expires_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 3;
                expiry.send_replace(Some(candidate.expires_at));
            }
            Ok(candidate)
        })
    }

    fn revoke<'a>(&'a self, _: &'a LoginSecret) -> LoginFuture<'a, ()> {
        Box::pin(async move {
            if self.fail_revoke {
                return Err(LoginError::ProviderUnavailable);
            }
            Ok(())
        })
    }
}

struct Harness {
    root: Context,
    platform: FiberHandle,
    facade: Arc<PlatformLoginService>,
    view: Arc<PlatformAccountView>,
    control: PlatformLoginControl,
    _runtime: Runtime,
    _lookup: Arc<LoginProviderLease>,
}

impl Harness {
    async fn start(data_dir: &Path) -> Self {
        Self::start_with_commands(data_dir, None).await
    }

    async fn start_with_commands(
        data_dir: &Path,
        commands: Option<PlatformLoginCommandBinding>,
    ) -> Self {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let root = runtime.context();
        let host = root.clone();
        let lookup: Arc<LoginProviderLease> = Arc::new(move || {
            host.lease_visible::<LoginProviderService>()
                .map_err(|_| LoginError::ProviderUnavailable)
        });
        let lock = Arc::new(File::open(data_dir.join("instance-test")).unwrap());
        let control = PlatformLoginControl::default();
        let platform = root
            .plugin(
                PlatformLoginPlugin,
                PlatformLoginPluginConfig::new(
                    data_dir.to_owned(),
                    Arc::downgrade(&lookup),
                    lock,
                    Some(Arc::new(PlatformLoginStorageKey::new([6; 32]).unwrap())),
                    control.clone(),
                )
                .with_commands(commands),
            )
            .await
            .unwrap();
        assert_eq!(platform.ready().await.unwrap().state, FiberState::Active);
        let facade = root.get::<PlatformLoginService>().unwrap();
        let facade = Arc::clone(facade.trace(root.clone()).original());
        let view = root.get::<PlatformAccountView>().unwrap();
        let view = Arc::clone(view.trace(root.clone()).original());
        Self {
            root,
            platform,
            facade,
            view,
            control,
            _runtime: runtime,
            _lookup: lookup,
        }
    }

    async fn mount(&self, provider: FakeProvider, generation: u64) -> FiberHandle {
        let handle = self
            .root
            .plugin(
                LoginProviderPlugin,
                LoginProviderPluginConfig::new(
                    Arc::new(provider),
                    None,
                    generation,
                    Duration::from_secs(1),
                ),
            )
            .await
            .unwrap();
        assert_eq!(handle.ready().await.unwrap().state, FiberState::Active);
        handle
    }

    async fn swap(
        &self,
        previous: FiberHandle,
        previous_generation: u64,
        provider: FakeProvider,
    ) -> FiberHandle {
        let mut replacement = None;
        self.control
            .change_provider(Some(previous_generation), async {
                previous.dispose().await.map_err(std::io::Error::other)?;
                replacement = Some(self.mount(provider, previous_generation + 1).await);
                Ok(())
            })
            .await
            .unwrap();
        replacement.unwrap()
    }
}

fn data_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    File::create(dir.path().join("instance-test")).unwrap();
    dir
}

fn owner() -> LoginCaller {
    LoginCaller::new("original-caller").unwrap()
}

fn login_command() -> (
    PlatformLoginCommand,
    mpsc::Receiver<PlatformLoginPrompt>,
    watch::Sender<bool>,
) {
    let (progress, prompts) = mpsc::channel(1);
    let (interrupt, interrupted) = watch::channel(false);
    (
        PlatformLoginCommand::Login {
            progress,
            interrupted,
        },
        prompts,
        interrupt,
    )
}

async fn expect_login_prompt(
    prompts: &mut mpsc::Receiver<PlatformLoginPrompt>,
) -> oneshot::Sender<()> {
    let prompt = tokio::time::timeout(COMMAND_TIMEOUT, prompts.recv())
        .await
        .unwrap()
        .expect("the login request did not send an authorization prompt");
    assert_eq!(prompt.verification_url, "https://example.test/verify");
    assert_eq!(prompt.user_code.as_deref(), Some("TEST-123"));
    prompt.displayed
}

async fn subject(service: &PlatformLoginService, scope: &LoginScope) -> Option<String> {
    service
        .status(scope)
        .await
        .unwrap()
        .session
        .map(|session| session.account.key.subject)
}

/// Previously signed-out scopes keep their version fences without exhausting admission.
#[tokio::test]
async fn sdv_signed_out_scopes_release_capacity_after_reopen() {
    let data = data_dir();
    let harness = Harness::start(data.path()).await;
    let steps = (0..128).map(|_| Step::Immediate("A", "domain-a"));
    harness
        .mount(FakeProvider::new("a", "https://a.example.test", steps), 1)
        .await;
    for i in 0..128 {
        let scope = LoginScope::new(format!("old-{i:03}")).unwrap();
        harness.facade.begin(&owner(), &scope).await.unwrap();
        assert!(harness.facade.logout(&scope).await.unwrap().had_session);
    }
    harness.platform.dispose().await.unwrap();
    drop(harness);

    let reopened = Harness::start(data.path()).await;
    assert!(reopened.view.snapshot().is_empty());
    let steps = [
        Step::Immediate("B", "domain-b"),
        Step::Immediate("A", "domain-a"),
    ];
    reopened
        .mount(FakeProvider::new("a", "https://a.example.test", steps), 1)
        .await;
    let new_scope = LoginScope::new("new-scope").unwrap();
    reopened.facade.begin(&owner(), &new_scope).await.unwrap();
    let recycled = LoginScope::new("old-000").unwrap();
    let LoginProgress::Authenticated(session) =
        reopened.facade.begin(&owner(), &recycled).await.unwrap()
    else {
        panic!("recycled scope should authenticate");
    };
    assert!(session.login_version > 1 && session.credential_version > 1);
    assert_eq!(
        subject(&reopened.facade, &new_scope).await.as_deref(),
        Some("B")
    );
}

/// A restored index full of naturally expired sessions can admit a new scope.
#[tokio::test]
async fn sdv_expired_scopes_release_capacity_after_reopen() {
    let data = data_dir();
    let harness = Harness::start(data.path()).await;
    let mut provider = FakeProvider::new(
        "a",
        "https://a.example.test",
        (0..128).map(|_| Step::Immediate("A", "domain-a")),
    );
    provider.session_lifetime_seconds = 3;
    harness.mount(provider, 1).await;
    let mut latest_expiry = 0;
    for i in 0..128 {
        let scope = LoginScope::new(format!("old-{i:03}")).unwrap();
        let LoginProgress::Authenticated(session) =
            harness.facade.begin(&owner(), &scope).await.unwrap()
        else {
            panic!("initial login failed");
        };
        latest_expiry = latest_expiry.max(session.expires_at);
    }
    harness.platform.dispose().await.unwrap();
    drop(harness);
    let expiry = UNIX_EPOCH + Duration::from_secs(latest_expiry);
    if let Ok(remaining) = expiry.duration_since(SystemTime::now()) {
        tokio::time::sleep(remaining).await;
    }
    let reopened = Harness::start(data.path()).await;
    let provider = FakeProvider::new(
        "a",
        "https://a.example.test",
        [Step::Immediate("B", "domain-b")],
    );
    reopened.mount(provider, 1).await;
    let old = LoginScope::new("old-000").unwrap();
    assert!(
        reopened
            .facade
            .status(&old)
            .await
            .unwrap()
            .session
            .is_none()
    );
    let new = LoginScope::new("new-scope").unwrap();
    reopened.facade.begin(&owner(), &new).await.unwrap();
    assert_eq!(subject(&reopened.facade, &new).await.as_deref(), Some("B"));
}

/// An authorization request that never returns an attempt ID must release its slot.
#[tokio::test]
async fn sdv_failed_and_abandoned_begins_release_attempt_capacity() {
    let data = data_dir();
    let harness = Harness::start(data.path()).await;
    let gate = Gate::new();
    let steps = (0..128)
        .map(|_| Step::Unavailable)
        .chain(std::iter::once(Step::Immediate("A", "domain-a")))
        .chain((0..128).map(|_| Step::Held("A", "domain-a", gate.clone())))
        .chain(std::iter::once(Step::Immediate("B", "domain-b")));
    harness
        .mount(FakeProvider::new("a", "https://a.example.test", steps), 1)
        .await;
    for i in 0..128 {
        let scope = LoginScope::new(format!("unavailable-{i}")).unwrap();
        assert_eq!(
            harness.facade.begin(&owner(), &scope).await,
            Err(LoginError::ProviderUnavailable)
        );
    }
    let scope = LoginScope::new("recovered").unwrap();
    harness.facade.begin(&owner(), &scope).await.unwrap();
    for i in 0..128 {
        let scope = LoginScope::new(format!("abandoned-{i}")).unwrap();
        let facade = harness.facade.clone();
        let mut request = tokio::spawn(async move { facade.begin(&owner(), &scope).await });
        tokio::select! {
            _ = gate.entering.notified() => {}
            result = &mut request => panic!("begin never reached the provider: {result:?}"),
        }
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
    }
    harness.facade.begin(&owner(), &scope).await.unwrap();
    assert_eq!(subject(&harness.facade, &scope).await.as_deref(), Some("B"));
}

/// SDV for an old response arriving while provider removal drains its lease.
#[tokio::test]
async fn sdv_disposed_provider_cannot_commit() {
    let data = data_dir();
    let gate = Gate::new();
    let harness = Harness::start(data.path()).await;
    let a = harness
        .mount(
            FakeProvider::new(
                "a",
                "https://a.example.test",
                [Step::Held("A", "domain-a", gate.clone())],
            ),
            1,
        )
        .await;
    let service = harness.facade.clone();
    let pending = tokio::spawn(async move { service.begin(&owner(), &LoginScope::global()).await });
    gate.entering.notified().await;
    let control = harness.control.clone();
    let retirement_started = Arc::new(Notify::new());
    let retiring = retirement_started.clone();
    let changing = tokio::spawn(async move {
        control
            .change_provider(Some(1), async move {
                retiring.notify_one();
                a.dispose().await.map_err(std::io::Error::other)?;
                Ok(())
            })
            .await
    });
    retirement_started.notified().await;
    gate.release.notify_one();
    changing.await.unwrap().unwrap();
    assert_eq!(pending.await.unwrap(), Err(LoginError::StaleResult));
    assert!(harness.view.snapshot().is_empty());
    let b = harness
        .mount(
            FakeProvider::new(
                "b",
                "https://b.example.test",
                [Step::Immediate("B", "domain-b")],
            ),
            2,
        )
        .await;
    let scope = LoginScope::global();
    assert!(matches!(
        harness.facade.begin(&owner(), &scope).await,
        Ok(LoginProgress::Authenticated(_))
    ));
    assert_eq!(subject(&harness.facade, &scope).await.as_deref(), Some("B"));
    b.dispose().await.unwrap();
    harness.platform.dispose().await.unwrap();
}

/// SDV for rebinding both host handles when a platform Fiber restarts with the same config.
#[tokio::test]
async fn sdv_platform_restart_rebinds_host_handles_and_revokes_the_old_client() {
    use PlatformLoginCommand as Command;
    use PlatformLoginCommandResult as Response;

    let data = data_dir();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let lookup: Arc<LoginProviderLease> = Arc::new(|| Err(LoginError::ProviderUnavailable));
    let control = PlatformLoginControl::default();
    let binding = PlatformLoginCommandBinding::default();
    let config = PlatformLoginPluginConfig::new(
        data.path().to_owned(),
        Arc::downgrade(&lookup),
        Arc::new(File::open(data.path().join("instance-test")).unwrap()),
        Some(Arc::new(PlatformLoginStorageKey::new([6; 32]).unwrap())),
        control.clone(),
    )
    .with_commands(Some(binding.clone()));
    let platform = root.plugin(PlatformLoginPlugin, config).await.unwrap();
    let original = platform.ready().await.unwrap();
    assert_eq!(original.state, FiberState::Active);
    let old_facade = root.get::<PlatformLoginService>().unwrap();
    let old_facade = Arc::clone(old_facade.trace(root.clone()).original());
    let old_client = binding.client(&root).unwrap();
    assert!(matches!(
        old_client.request(Command::Status).await,
        Ok(Response::Status(_))
    ));
    control
        .change_provider(None, async { Ok(()) })
        .await
        .unwrap();

    let restarted = platform.restart().await.unwrap();
    assert_eq!(restarted.state, FiberState::Active);
    assert_eq!(restarted.fiber_id, original.fiber_id);
    assert_ne!(restarted.generation_id, original.generation_id);
    assert_eq!(
        old_facade.status(&LoginScope::global()).await,
        Err(LoginError::ProviderUnavailable)
    );
    assert!(matches!(
        old_client.request(Command::Status).await,
        Err(LoginError::ProviderUnavailable)
    ));
    let new_client = binding.client(&root).unwrap();
    assert!(matches!(
        new_client.request(Command::Status).await,
        Ok(Response::Status(_))
    ));
    control
        .change_provider(None, async { Ok(()) })
        .await
        .unwrap();

    let disposed = platform.dispose().await.unwrap();
    assert!(disposed.cleanup_failures.is_empty());
    assert!(matches!(
        binding.client(&root),
        Err(LoginError::ProviderUnavailable)
    ));
    assert!(
        control
            .change_provider(None, async { Ok(()) })
            .await
            .is_err()
    );
}

/// SDV for a CLI event client that stays on the original platform interface through a provider swap.
#[tokio::test]
async fn sdv_same_event_client_observes_provider_replacement() {
    use PlatformLoginCommand as Command;
    use PlatformLoginCommandResult as Response;

    let data = data_dir();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let slot = ServiceSlot::<LoginProviderService>::new(root.clone());
    let provider_slot = slot.clone();
    let lookup: Arc<LoginProviderLease> = Arc::new(move || {
        provider_slot
            .lease()
            .map_err(|_| LoginError::ProviderUnavailable)
    });
    let control = PlatformLoginControl::default();
    let binding = PlatformLoginCommandBinding::default();
    let lock = Arc::new(File::open(data.path().join("instance-test")).unwrap());
    let input = PlatformLoginPluginConfig::new(
        data.path().to_owned(),
        Arc::downgrade(&lookup),
        lock,
        Some(Arc::new(PlatformLoginStorageKey::new([6; 32]).unwrap())),
        control.clone(),
    )
    .with_commands(Some(binding.clone()));
    let platform = root.plugin(PlatformLoginPlugin, input).await.unwrap();
    assert_eq!(platform.ready().await.unwrap().state, FiberState::Active);
    let client = Arc::new(binding.client(&root).unwrap());
    let install = |provider: FakeProvider, generation| {
        let slot = &slot;
        async move {
            let input = LoginProviderPluginConfig::new(
                Arc::new(provider),
                None,
                generation,
                Duration::from_secs(1),
            );
            let prepared = Factory.prepare_login_provider(input)?;
            slot.replace(slot.status().revision(), prepared)
                .await
                .map(|_| ())
                .map_err(std::io::Error::other)
        }
    };
    let (login, _prompts, _interrupt) = login_command();
    assert!(matches!(
        client.request(login).await,
        Err(LoginError::ProviderUnavailable)
    ));

    let gate = Gate::new();
    let mut first = FakeProvider::new(
        "fixture",
        "https://a.example.test",
        [Step::Immediate("A", "domain-a"), Step::Pending],
    );
    first
        .polls
        .get_mut()
        .unwrap()
        .push_back(PollStep::Held("stale-a", "domain-a", gate.clone()));
    control
        .change_provider(None, install(first, 1))
        .await
        .unwrap();
    let (login, _prompts, _interrupt) = login_command();
    let Response::Login(PlatformLoginOutcome::Authenticated(first)) =
        client.request(login).await.unwrap()
    else {
        panic!("the event client did not authenticate A");
    };
    assert_eq!(first.account.key.subject, "A");

    let (login, mut prompts, _interrupt) = login_command();
    let outgoing = {
        let client = client.clone();
        tokio::spawn(async move { client.request(login).await })
    };
    let displayed = expect_login_prompt(&mut prompts).await;
    assert!(
        tokio::time::timeout(
            PROVIDER_POLL_INTERVAL + Duration::from_millis(250),
            gate.entering.notified(),
        )
        .await
        .is_err(),
        "the provider was polled before the prompt was displayed"
    );
    assert!(!outgoing.is_finished());
    displayed.send(()).unwrap();
    tokio::time::timeout(COMMAND_TIMEOUT, gate.entering.notified())
        .await
        .unwrap();
    let new_gate = Gate::new();
    let mut second = FakeProvider::new("fixture", "https://b.example.test", [Step::Pending]);
    second.polls.get_mut().unwrap().extend([
        PollStep::Pending,
        PollStep::Held("B", "domain-b", new_gate.clone()),
    ]);
    control
        .change_provider(Some(1), install(second, 2))
        .await
        .unwrap();
    let Response::Status(after_switch) = client.request(Command::Status).await.unwrap() else {
        panic!("the event client did not return status after the swap");
    };
    assert!(after_switch.provider_available);
    assert!(after_switch.session.is_none());
    let (login, mut prompts, _interrupt) = login_command();
    let incoming = {
        let client = client.clone();
        tokio::spawn(async move { client.request(login).await })
    };
    expect_login_prompt(&mut prompts).await.send(()).unwrap();
    tokio::time::timeout(COMMAND_TIMEOUT, new_gate.entering.notified())
        .await
        .unwrap();
    assert!(!incoming.is_finished());
    new_gate.release.notify_one();
    let Response::Login(PlatformLoginOutcome::Authenticated(second)) =
        tokio::time::timeout(COMMAND_TIMEOUT, incoming)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    else {
        panic!("the same event client did not authenticate B");
    };
    assert_eq!(second.account.key.subject, "B");
    assert_ne!(first.account.key.authority, second.account.key.authority);
    assert!(
        tokio::time::timeout(COMMAND_TIMEOUT, prompts.recv())
            .await
            .unwrap()
            .is_none(),
        "the login sent a second prompt"
    );
    gate.release.notify_one();
    assert!(matches!(
        tokio::time::timeout(COMMAND_TIMEOUT, outgoing)
            .await
            .unwrap()
            .unwrap(),
        Err(LoginError::StaleResult)
    ));
    let Response::Status(status) = client.request(Command::Status).await.unwrap() else {
        panic!("the event client did not read B's committed public state");
    };
    assert_eq!(status.session, Some(second));
    assert!(slot.close().await.into_iter().all(|report| report.is_ok()));
    platform.dispose().await.unwrap();
}

/// A stopped request cancels authorization during display or polling without signing in.
#[tokio::test]
async fn sdv_event_login_cancels_on_interrupt_output_close_or_abandonment() {
    enum Stop {
        DisplayFailed,
        Interrupt,
        OutputClosed,
        Abandoned,
    }

    let data = data_dir();
    let binding = PlatformLoginCommandBinding::default();
    let harness = Harness::start_with_commands(data.path(), Some(binding.clone())).await;
    let client = Arc::new(binding.client(&harness.root).unwrap());
    let gate = Gate::new();
    let (cancelled, mut cancellations) = mpsc::unbounded_channel();
    let mut provider = FakeProvider::new(
        "fixture",
        "https://example.test",
        [Step::Pending, Step::Pending, Step::Pending, Step::Pending],
    );
    provider
        .polls
        .get_mut()
        .unwrap()
        .extend((0..3).map(|_| PollStep::Held("should-not-sign-in", "fixture", gate.clone())));
    provider.cancelled = Some(cancelled);
    let provider = harness.mount(provider, 1).await;

    for stop in [
        Stop::DisplayFailed,
        Stop::Interrupt,
        Stop::OutputClosed,
        Stop::Abandoned,
    ] {
        let (login, mut prompts, interrupt) = login_command();
        let request = {
            let client = client.clone();
            tokio::spawn(async move { client.request(login).await })
        };
        let displayed = expect_login_prompt(&mut prompts).await;
        if matches!(stop, Stop::DisplayFailed) {
            drop(displayed);
        } else {
            displayed.send(()).unwrap();
            tokio::time::timeout(COMMAND_TIMEOUT, gate.entering.notified())
                .await
                .unwrap();
        }
        let settlement = match stop {
            Stop::DisplayFailed => Some(request),
            Stop::Interrupt => {
                interrupt.send(true).unwrap();
                Some(request)
            }
            Stop::OutputClosed => {
                drop(prompts);
                Some(request)
            }
            Stop::Abandoned => {
                request.abort();
                assert!(matches!(request.await, Err(error) if error.is_cancelled()));
                None
            }
        };
        if let Some(request) = settlement {
            let outcome = tokio::time::timeout(COMMAND_TIMEOUT, request)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(matches!(
                outcome,
                PlatformLoginCommandResult::Login(PlatformLoginOutcome::Terminal(
                    LoginTerminal::Cancelled
                ))
            ));
        }
        assert_eq!(
            tokio::time::timeout(COMMAND_TIMEOUT, cancellations.recv())
                .await
                .unwrap(),
            Some(())
        );
        assert!(matches!(
            cancellations.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let PlatformLoginCommandResult::Status(status) =
            client.request(PlatformLoginCommand::Status).await.unwrap()
        else {
            panic!("the event client did not return status after cancellation");
        };
        assert!(status.session.is_none());
    }

    // The unreleased gate exposes any poll left holding the provider lease.
    tokio::time::timeout(COMMAND_TIMEOUT, provider.dispose())
        .await
        .unwrap()
        .unwrap();
    harness.platform.dispose().await.unwrap();
}

/// SDV for a storage write failure followed by restart from the prior snapshot.
#[tokio::test]
async fn sdv_failed_commit_preserves_previous_login() {
    let data = data_dir();
    let renamed = data.path().with_extension("offline");
    let scope = LoginScope::global();
    let harness = Harness::start(data.path()).await;
    let provider = harness
        .mount(
            FakeProvider::new(
                "a",
                "https://a.example.test",
                [
                    Step::Immediate("A", "domain-a"),
                    Step::Immediate("B", "domain-a"),
                ],
            ),
            1,
        )
        .await;
    harness.facade.begin(&owner(), &scope).await.unwrap();
    let mut profile = harness.view.subscribe();
    let published = profile.borrow_and_update().clone();
    assert_eq!(published[&scope].account.key.subject, "A");
    fs::rename(data.path(), &renamed).unwrap();
    let failure = harness.facade.begin(&owner(), &scope).await;
    fs::rename(&renamed, data.path()).unwrap();
    assert_eq!(failure, Err(LoginError::Storage));
    assert!(!profile.has_changed().unwrap());
    assert_eq!(harness.view.snapshot(), published);
    assert_eq!(subject(&harness.facade, &scope).await.as_deref(), Some("A"));
    provider.dispose().await.unwrap();
    harness.platform.dispose().await.unwrap();
    let recovered = Harness::start(data.path()).await;
    assert_eq!(
        subject(&recovered.facade, &scope).await.as_deref(),
        Some("A")
    );
}

/// SDV for withdrawing existing public sessions on an unconfirmed credential write.
#[tokio::test]
async fn sdv_unconfirmed_commit_withdraws_the_public_account_view() {
    let data = data_dir();
    let scope = LoginScope::global();
    let project = LoginScope::new("fixture-project").unwrap();
    let harness = Harness::start(data.path()).await;
    let provider = harness
        .mount(
            FakeProvider::new(
                "a",
                "https://a.example.test",
                [
                    Step::Immediate("A", "domain-a"),
                    Step::Immediate("project-A", "domain-a"),
                ],
            ),
            1,
        )
        .await;
    harness.facade.begin(&owner(), &scope).await.unwrap();
    harness.facade.begin(&owner(), &project).await.unwrap();
    let mut profile = harness.view.subscribe();
    {
        let published = profile.borrow_and_update();
        assert_eq!(published[&scope].account.key.subject, "A");
        assert_eq!(published[&project].account.key.subject, "project-A");
    }

    // A directory at the sealed path prevents replacement and authenticated readback.
    let sealed = data.path().join("platform-login.v1.sealed");
    let original = data.path().join("fixture-original-sealed");
    fs::rename(&sealed, &original).unwrap();
    fs::create_dir(&sealed).unwrap();
    let result = harness.facade.logout(&scope).await;
    fs::remove_dir(&sealed).unwrap();
    fs::rename(&original, &sealed).unwrap();

    assert_eq!(result, Err(LoginError::Storage));
    assert!(profile.has_changed().unwrap());
    assert!(profile.borrow_and_update().is_empty());
    assert!(harness.view.snapshot().is_empty());
    assert_eq!(
        harness.facade.status(&scope).await,
        Err(LoginError::Storage)
    );

    // A replacement with the same account binding would ordinarily republish both sessions.
    let replacement = harness
        .swap(
            provider,
            1,
            FakeProvider::new("a", "https://a.example.test", []),
        )
        .await;
    assert!(!profile.has_changed().unwrap());
    assert!(harness.view.snapshot().is_empty());
    assert_eq!(
        harness.facade.status(&project).await,
        Err(LoginError::Storage)
    );
    replacement.dispose().await.unwrap();
    harness.platform.dispose().await.unwrap();
}

/// SDV for a readable account view when the optional protected store cannot be opened.
#[tokio::test]
async fn sdv_optional_unreadable_store_keeps_account_view_empty() {
    let data = data_dir();
    let sealed = data.path().join("platform-login.v1.sealed");
    let corrupt = b"malformed sealed snapshot";
    fs::write(&sealed, corrupt).unwrap();
    let harness = Harness::start(data.path()).await;
    assert!(harness.view.snapshot().is_empty());
    assert_eq!(
        harness.facade.status(&LoginScope::global()).await,
        Err(LoginError::Storage)
    );
    assert_eq!(fs::read(sealed).unwrap(), corrupt);
}

/// SDV for completing local logout before two independent remote responses.
#[tokio::test]
async fn sdv_logout_fences_pending_login_and_refresh() {
    let data = data_dir();
    let login_gate = Gate::new();
    let refresh_gate = Gate::new();
    let harness = Harness::start(data.path()).await;
    let mut provider = FakeProvider::new(
        "a",
        "https://a.example.test",
        [
            Step::Immediate("A", "domain-a"),
            Step::Held("B", "domain-a", login_gate.clone()),
        ],
    );
    provider.refresh_gate = Some(refresh_gate.clone());
    let _provider = harness.mount(provider, 1).await;
    let scope = LoginScope::global();
    harness.facade.begin(&owner(), &scope).await.unwrap();
    let service = harness.facade.clone();
    let login = tokio::spawn(async move { service.begin(&owner(), &LoginScope::global()).await });
    login_gate.entering.notified().await;
    let service = harness.facade.clone();
    let refresh = tokio::spawn(async move {
        service
            .refresh(&LoginScope::global(), RefreshReason::Explicit)
            .await
    });
    refresh_gate.entering.notified().await;
    assert_eq!(
        harness.facade.logout(&scope).await.unwrap().remote,
        RemoteRevocation::Revoked
    );
    login_gate.release.notify_one();
    refresh_gate.release.notify_one();
    assert_eq!(login.await.unwrap(), Err(LoginError::StaleResult));
    assert_eq!(refresh.await.unwrap(), Err(LoginError::StaleResult));
    assert_eq!(subject(&harness.facade, &scope).await, None);
    assert!(harness.view.snapshot().is_empty());
}

/// SDV for preserving an independent login when the previous session cannot be refreshed.
#[tokio::test]
async fn sdv_refresh_invalidation_preserves_pending_login() {
    let data = data_dir();
    let login_gate = Gate::new();
    let harness = Harness::start(data.path()).await;
    let provider = FakeProvider::new(
        "a",
        "https://a.example.test",
        [
            Step::Immediate("old-account", "domain-a"),
            Step::Held("new-account", "domain-a", login_gate.clone()),
        ],
    );
    let _provider = harness.mount(provider, 1).await;
    let scope = LoginScope::global();
    harness.facade.begin(&owner(), &scope).await.unwrap();
    let service = harness.facade.clone();
    let login = tokio::spawn(async move { service.begin(&owner(), &LoginScope::global()).await });
    login_gate.entering.notified().await;

    // The fake provider's refresh always returns account A, so it cannot renew old-account.
    assert_eq!(
        harness
            .facade
            .refresh(&scope, RefreshReason::Explicit)
            .await,
        Err(LoginError::ReauthenticationRequired)
    );
    assert_eq!(subject(&harness.facade, &scope).await, None);
    assert!(harness.view.snapshot().is_empty());

    login_gate.release.notify_one();
    let LoginProgress::Authenticated(session) = login.await.unwrap().unwrap() else {
        panic!("the independent login should complete");
    };
    assert_eq!(session.account.key.subject, "new-account");
    assert_eq!(
        subject(&harness.facade, &scope).await.as_deref(),
        Some("new-account")
    );
    assert_eq!(harness.view.snapshot().get(&scope), Some(&session));
}

/// SDV for distinct account keys even when the user-visible subject matches.
#[tokio::test]
async fn sdv_account_key_isolates_provider_authority_and_domain() {
    let data = data_dir();
    let harness = Harness::start(data.path()).await;
    let a = harness
        .mount(
            FakeProvider::new(
                "a",
                "https://a.example.test",
                [
                    Step::Immediate("A", "domain-a"),
                    Step::Immediate("A", "domain-b"),
                ],
            ),
            1,
        )
        .await;
    let first = LoginScope::new("first").unwrap();
    let other_domain = LoginScope::new("other-domain").unwrap();
    let other_provider = LoginScope::new("other-provider").unwrap();
    let other_authority = LoginScope::new("other-authority").unwrap();
    harness.facade.begin(&owner(), &first).await.unwrap();
    harness.facade.begin(&owner(), &other_domain).await.unwrap();
    let view = harness.view.snapshot();
    let first_key = view.get(&first).unwrap().account.key.clone();
    let other_domain_key = &view.get(&other_domain).unwrap().account.key;
    let mut expected = first_key.clone();
    expected.domain = "domain-b".into();
    assert_eq!(other_domain_key, &expected);
    assert_eq!(
        harness
            .facade
            .refresh(&first, RefreshReason::Explicit)
            .await
            .unwrap()
            .account
            .key,
        first_key
    );

    let mut updates = harness.view.subscribe();
    updates.borrow_and_update();
    let b = harness
        .swap(
            a,
            1,
            FakeProvider::new(
                "b",
                "https://a.example.test",
                [Step::Immediate("A", "domain-a")],
            ),
        )
        .await;
    assert!(updates.has_changed().unwrap());
    assert!(updates.borrow_and_update().is_empty());
    assert!(
        harness
            .facade
            .status(&first)
            .await
            .unwrap()
            .session
            .is_none()
    );
    assert_eq!(
        harness
            .facade
            .refresh(&first, RefreshReason::Explicit)
            .await,
        Err(LoginError::ReauthenticationRequired)
    );

    harness
        .facade
        .begin(&owner(), &other_provider)
        .await
        .unwrap();
    let view = harness.view.snapshot();
    let provider_key = &view.get(&other_provider).unwrap().account.key;
    let mut expected = first_key.clone();
    expected.provider_id = "b".into();
    assert_eq!(provider_key, &expected);

    let _c = harness
        .swap(
            b,
            2,
            FakeProvider::new(
                "b",
                "https://b.example.test",
                [Step::Immediate("A", "domain-a")],
            ),
        )
        .await;
    assert!(harness.view.snapshot().is_empty());
    assert!(
        harness
            .facade
            .status(&other_provider)
            .await
            .unwrap()
            .session
            .is_none()
    );

    harness
        .facade
        .begin(&owner(), &other_authority)
        .await
        .unwrap();
    expected.authority = "https://b.example.test".into();
    assert_eq!(
        harness
            .view
            .snapshot()
            .get(&other_authority)
            .unwrap()
            .account
            .key,
        expected
    );
}

/// SDV for distinct publications for platform and verified enterprise identity.
#[tokio::test]
async fn sdv_neutral_profile_preserves_release_targeting() {
    let data = data_dir();
    let harness = Harness::start(data.path()).await;
    let enterprise = AuthenticatedUserProfilePublisher::default();
    enterprise.publish(Some(AuthenticatedUserProfile {
        account: "enterprise-user".into(),
        department: "enterprise-department".into(),
    }));
    let enterprise_view = enterprise.service();
    let original = enterprise_view.snapshot();
    let _provider = harness
        .mount(
            FakeProvider::new(
                "a",
                "https://a.example.test",
                [Step::Immediate("A", "domain-a")],
            ),
            1,
        )
        .await;
    let scope = LoginScope::global();
    harness.facade.begin(&owner(), &scope).await.unwrap();
    assert_eq!(
        harness
            .view
            .snapshot()
            .get(&scope)
            .unwrap()
            .account
            .key
            .subject,
        "A"
    );
    let unchanged = enterprise_view.snapshot();
    assert_eq!(unchanged.revision, original.revision);
    assert_eq!(unchanged.profile.unwrap().account, "enterprise-user");
}

/// SDV for durable logout even when the provider cannot confirm revocation.
#[tokio::test]
async fn sdv_logout_cleanup_failure_does_not_restore_credentials() {
    let data = data_dir();
    let harness = Harness::start(data.path()).await;
    let mut provider = FakeProvider::new(
        "a",
        "https://a.example.test",
        [Step::Immediate("A", "domain-a")],
    );
    provider.fail_revoke = true;
    let provider = harness.mount(provider, 1).await;
    let scope = LoginScope::global();
    harness.facade.begin(&owner(), &scope).await.unwrap();
    let outcome = harness.facade.logout(&scope).await.unwrap();
    assert!(outcome.had_session);
    assert_eq!(outcome.remote, RemoteRevocation::Unconfirmed);
    provider.dispose().await.unwrap();
    harness.platform.dispose().await.unwrap();
    let recovered = Harness::start(data.path()).await;
    assert_eq!(subject(&recovered.facade, &scope).await, None);
    assert!(recovered.view.snapshot().is_empty());
}

/// SDV for caller-bound polling and idempotent cancellation.
#[tokio::test]
async fn sdv_other_caller_cannot_poll_or_cancel_attempt() {
    let data = data_dir();
    let harness = Harness::start(data.path()).await;
    let _provider = harness
        .mount(
            FakeProvider::new("a", "https://a.example.test", [Step::Pending]),
            1,
        )
        .await;
    let scope = LoginScope::global();
    let LoginProgress::AwaitingUser { attempt_id, .. } =
        harness.facade.begin(&owner(), &scope).await.unwrap()
    else {
        panic!("provider should have supplied a pending attempt");
    };
    let other = LoginCaller::new("different-caller").unwrap();
    let another_scope = LoginScope::new("different-scope").unwrap();
    assert_eq!(
        harness.facade.poll(&other, &scope, &attempt_id).await,
        Err(LoginError::AttemptUnavailable)
    );
    assert_eq!(
        harness.facade.cancel(&other, &scope, &attempt_id).await,
        Err(LoginError::AttemptUnavailable)
    );
    assert_eq!(
        harness
            .facade
            .poll(&owner(), &another_scope, &attempt_id)
            .await,
        Err(LoginError::AttemptUnavailable)
    );
    assert!(matches!(
        harness.facade.poll(&owner(), &scope, &attempt_id).await,
        Ok(LoginProgress::AwaitingUser { .. })
    ));
    for _ in 0..2 {
        assert_eq!(
            harness.facade.cancel(&owner(), &scope, &attempt_id).await,
            Ok(LoginProgress::Terminal(LoginTerminal::Cancelled))
        );
    }
}

/// SDV for coalescing renewal without coupling provider work to a single waiter.
#[tokio::test]
async fn sdv_refresh_survives_waiter_cancellation_and_advances_only_credential_version() {
    let data = data_dir();
    let gate = Gate::new();
    let mut provider = FakeProvider::new(
        "a",
        "https://a.example.test",
        [Step::Immediate("A", "domain-a")],
    );
    provider.refresh_gate = Some(gate.clone());
    let calls = provider.refresh_calls.clone();
    let harness = Harness::start(data.path()).await;
    let _provider = harness.mount(provider, 1).await;
    let scope = LoginScope::global();
    harness.facade.begin(&owner(), &scope).await.unwrap();

    let service = harness.facade.clone();
    let first = tokio::spawn(async move {
        service
            .refresh(&LoginScope::global(), RefreshReason::Explicit)
            .await
    });
    gate.entering.notified().await;
    let mut second = pin!(harness.facade.refresh(&scope, RefreshReason::Expiring));
    tokio::select! {
        biased;
        result = &mut second => panic!("refresh completed before provider released: {result:?}"),
        () = tokio::task::yield_now() => {}
    }
    first.abort();
    gate.release.notify_one();
    let renewed = tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renewed.login_version, 1);
    assert_eq!(renewed.credential_version, 2);
    assert_eq!(renewed.account.key.subject, "A");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

/// SDV for a refresh candidate expiring behind the commit lock during failed replacement.
#[tokio::test(flavor = "current_thread")]
async fn sdv_refresh_expiring_behind_commit_lock_clears_the_persisted_session() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let data = data_dir();
        let harness = Harness::start(data.path()).await;
        let refresh_gate = Gate::new();
        let replacement_gate = Gate::new();
        let (candidate_expiry, mut observed_expiry) = watch::channel(None);
        let mut provider = FakeProvider::new(
            "a",
            "https://a.example.test",
            [Step::Immediate("A", "domain-a")],
        );
        provider.refresh_gate = Some(refresh_gate.clone());
        provider.refresh_candidate_expiry = Some(candidate_expiry);
        let mounted = harness.mount(provider, 1).await;
        let scope = LoginScope::global();
        harness.facade.begin(&owner(), &scope).await.unwrap();
        let first_session = harness.view.snapshot().get(&scope).unwrap().clone();

        let service = harness.facade.clone();
        let refresh = tokio::spawn(async move {
            service
                .refresh(&LoginScope::global(), RefreshReason::Explicit)
                .await
        });
        refresh_gate.entering.notified().await;

        let control = harness.control.clone();
        let blocked_probe = replacement_gate.clone();
        let replacement = tokio::spawn(async move {
            control
                .change_provider(Some(1), async move {
                    blocked_probe.wait().await;
                    Err(std::io::Error::other("candidate readiness failed"))
                })
                .await
        });
        replacement_gate.entering.notified().await;
        refresh_gate.release.notify_one();

        // On this current-thread runtime, delivering the response and trying
        // the locked commit run in the same poll before this waiter resumes.
        let expires_at = observed_expiry
            .wait_for(Option::is_some)
            .await
            .unwrap()
            .unwrap();
        let deadline = UNIX_EPOCH + Duration::from_secs(expires_at);
        assert!(SystemTime::now() < deadline);
        assert_eq!(harness.view.snapshot().get(&scope), Some(&first_session));
        while let Ok(remaining) = deadline.duration_since(SystemTime::now()) {
            tokio::time::sleep(remaining + Duration::from_millis(1)).await;
        }

        replacement_gate.release.notify_one();
        assert!(replacement.await.unwrap().is_err());
        assert_eq!(
            refresh.await.unwrap(),
            Err(LoginError::ReauthenticationRequired)
        );
        let status = harness.facade.status(&scope).await.unwrap();
        assert!(status.provider_available);
        assert!(status.session.is_none());
        assert!(harness.view.snapshot().is_empty());

        mounted.dispose().await.unwrap();
        harness.platform.dispose().await.unwrap();
        drop(harness);
        let reopened = Harness::start(data.path()).await;
        assert!(reopened.view.snapshot().is_empty());
        assert!(
            reopened
                .facade
                .status(&scope)
                .await
                .unwrap()
                .session
                .is_none()
        );
    })
    .await
    .expect("refresh fixture did not reach all synchronization points");
}
