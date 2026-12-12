//! Platform login through the public bootstrap and normal command dispatcher.

use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use configuration_and_feature_flags_contracts::config::Profile;
use core_bootstrap::{
    LocalService,
    platform_login::{self, PlatformLoginExtension},
};
use identity_and_credentials_contracts::{
    platform_login::{
        LoginCaller, LoginError, LoginInteraction, LoginProgress, LoginProviderCapabilities,
        LoginProviderManifest, LoginProviderReadiness, LoginScope, LoginSecret, LoginTerminal,
        PlatformAccount, PlatformAccountKey, PlatformLoginStorageKey, ProviderBegin, ProviderPoll,
        VerifiedLogin,
    },
    services::{LoginFuture, LoginProvider, PlatformLoginService},
};
use std::{
    ffi::OsString,
    future::ready,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, oneshot},
};

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

async fn get(address: SocketAddr, path: &str, headers: &str) -> String {
    request(address, "GET", path, headers, "").await
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

const FIXTURE_CREDENTIAL: &str = "test-platform-session-opaque";
const FIXTURE_ATTEMPT: &str = "test-platform-provider-attempt-opaque";
const VERIFICATION_URL: &str = "https://login.example.invalid/device";
const REQUIRED_PROFILE_YAML: &str = "runtime:\n  health_probe_deadline_seconds: 1\nsecurity:\n  platform_login:\n    mode: required\n    expected_provider_id: fixture\n";

struct FakeProvider {
    manifest: LoginProviderManifest,
    readiness: Result<LoginProviderReadiness, LoginError>,
    readiness_delay: Duration,
    hangs: bool,
    cancellation: Option<(PathBuf, Duration)>,
    poll_gate: Option<Arc<PollGate>>,
    #[cfg(unix)]
    interrupt_on_verified_begin: bool,
    probes: AtomicUsize,
    begins: AtomicUsize,
    synthetic_subject: &'static str,
}

#[derive(Default)]
struct PollGate {
    entered: Notify,
    release: Notify,
}

impl FakeProvider {
    fn new(provider_id: &str, synthetic_subject: &'static str) -> Self {
        Self {
            manifest: LoginProviderManifest {
                api_major: 1,
                provider_id: provider_id.into(),
                authority: "https://login.example.invalid".into(),
                capabilities: LoginProviderCapabilities {
                    refresh: true,
                    revoke: true,
                },
            },
            readiness: Ok(LoginProviderReadiness::Ready),
            readiness_delay: Duration::ZERO,
            hangs: false,
            cancellation: None,
            poll_gate: None,
            #[cfg(unix)]
            interrupt_on_verified_begin: false,
            probes: AtomicUsize::new(0),
            begins: AtomicUsize::new(0),
            synthetic_subject,
        }
    }

    fn verified(&self) -> VerifiedLogin {
        VerifiedLogin {
            account: PlatformAccount {
                key: PlatformAccountKey {
                    provider_id: self.manifest.provider_id.clone(),
                    authority: self.manifest.authority.clone(),
                    domain: "test-tenant".into(),
                    subject: self.synthetic_subject.into(),
                },
                display_name: Some("Test User".into()),
                avatar_url: None,
                email: None,
            },
            credential: LoginSecret::new(FIXTURE_CREDENTIAL.into()).unwrap(),
            expires_at: 4_000_000_000,
        }
    }
}

impl LoginProvider for FakeProvider {
    fn manifest(&self) -> &LoginProviderManifest {
        &self.manifest
    }

    fn readiness(&self) -> LoginFuture<'_, LoginProviderReadiness> {
        self.probes.fetch_add(1, Ordering::SeqCst);
        if self.hangs {
            return Box::pin(std::future::pending());
        }
        Box::pin(async {
            if !self.readiness_delay.is_zero() {
                tokio::time::sleep(self.readiness_delay).await;
            }
            self.readiness
        })
    }

    fn begin<'a>(&'a self, _: &'a LoginScope) -> LoginFuture<'a, ProviderBegin> {
        self.begins.fetch_add(1, Ordering::SeqCst);
        #[cfg(unix)]
        if self.interrupt_on_verified_begin {
            return Box::pin(async {
                let signaled = std::process::Command::new("kill")
                    .args(["-INT", &std::process::id().to_string()])
                    .status()
                    .unwrap();
                assert!(signaled.success());
                // Let the CLI receive the signal while the already started
                // begin still has no result or exposed attempt identifier.
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(ProviderBegin::Authenticated(self.verified()))
            });
        }
        Box::pin(ready(Ok(ProviderBegin::Pending {
            attempt: LoginSecret::new(FIXTURE_ATTEMPT.into()).unwrap(),
            interaction: LoginInteraction {
                verification_url: VERIFICATION_URL.into(),
                user_code: Some("A232".into()),
                expires_in: Duration::from_secs(60),
                poll_interval: Duration::from_millis(25),
            },
        })))
    }

    fn poll<'a>(&'a self, attempt: &'a LoginSecret) -> LoginFuture<'a, ProviderPoll> {
        assert_eq!(attempt.expose(), FIXTURE_ATTEMPT);
        if self.cancellation.is_some() {
            return Box::pin(ready(Ok(ProviderPoll::Pending {
                retry_after: Duration::from_millis(25),
            })));
        }
        Box::pin(async {
            if let Some(gate) = &self.poll_gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            Ok(ProviderPoll::Authenticated(self.verified()))
        })
    }

    fn cancel<'a>(&'a self, _: &'a LoginSecret) -> LoginFuture<'a, ()> {
        Box::pin(async move {
            if let Some((marker, delay)) = &self.cancellation {
                tokio::fs::write(marker.with_extension("started"), "started\n")
                    .await
                    .map_err(|_| LoginError::Storage)?;
                tokio::time::sleep(*delay).await;
                tokio::fs::write(marker, "cancelled\n")
                    .await
                    .map_err(|_| LoginError::Storage)?;
            }
            Ok(())
        })
    }

    fn refresh<'a>(&'a self, credential: &'a LoginSecret) -> LoginFuture<'a, VerifiedLogin> {
        assert_eq!(credential.expose(), FIXTURE_CREDENTIAL);
        Box::pin(ready(Ok(self.verified())))
    }

    fn revoke<'a>(&'a self, credential: &'a LoginSecret) -> LoginFuture<'a, ()> {
        assert_eq!(credential.expose(), FIXTURE_CREDENTIAL);
        Box::pin(ready(Ok(())))
    }
}

fn composition(provider: Arc<FakeProvider>) -> PlatformLoginExtension {
    PlatformLoginExtension::with_login_provider(provider)
        .with_platform_login_storage_key(storage_key())
}

fn empty_composition() -> PlatformLoginExtension {
    PlatformLoginExtension::default().with_platform_login_storage_key(storage_key())
}

fn storage_key() -> PlatformLoginStorageKey {
    PlatformLoginStorageKey::new([19; 32]).unwrap()
}

fn required_profile() -> Profile {
    Profile::from_yaml("required provider fixture", REQUIRED_PROFILE_YAML).unwrap()
}

async fn open(
    data: &Path,
    profile: &Profile,
    composition: PlatformLoginExtension,
) -> io::Result<LocalService> {
    LocalService::open_with_login_extension(
        &data.canonicalize()?,
        loopback(),
        "local-test-launcher",
        profile,
        composition,
    )
    .await
}

async fn complete(login: &PlatformLoginService) -> String {
    let caller = LoginCaller::new("terminal").unwrap();
    let scope = LoginScope::global();
    let LoginProgress::AwaitingUser {
        attempt_id,
        interaction,
    } = login.begin(&caller, &scope).await.unwrap()
    else {
        panic!("fake provider did not request approval");
    };
    tokio::time::sleep(interaction.poll_interval).await;
    let LoginProgress::Authenticated(session) =
        login.poll(&caller, &scope, &attempt_id).await.unwrap()
    else {
        panic!("fake provider did not complete");
    };
    session.account.key.subject
}

/// SDV for optional providers and native device access.
/// # Brief
/// Open default Core, verify typed login absence, then check health and device authentication.
#[tokio::test]
async fn sdv_optional_provider_preserves_device_access() {
    use core_bootstrap::device_credentials::TokenScope;

    let directory = tempfile::tempdir().unwrap();
    let service = open(
        directory.path(),
        &Profile::default(),
        PlatformLoginExtension::default(),
    )
    .await
    .unwrap();
    let login = service.platform_login().unwrap();
    let tree = service
        .native_plugin_loader()
        .unwrap()
        .configuration()
        .unwrap();
    assert!(tree.store("platform-login").unwrap().runtime.is_some());
    assert!(tree.store("platform-login-provider-1").is_none());
    let scope = LoginScope::global();
    let caller = LoginCaller::new("terminal").unwrap();
    let status = login.status(&scope).await.unwrap();
    assert!(!status.provider_available);
    assert!(status.session.is_none());
    assert!(matches!(
        login.begin(&caller, &scope).await,
        Err(LoginError::ProviderUnavailable)
    ));
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("desktop", "local-user", "keychain:test-platform-login")
        .unwrap();
    let token = devices
        .issue_token("desktop", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    assert!(
        get(address, "/health", "")
            .await
            .starts_with("HTTP/1.1 200")
    );
    let headers = format!("Authorization: Bearer {}\r\n", token.expose_secret());
    assert!(
        get(address, "/api/v1/status", &headers)
            .await
            .starts_with("HTTP/1.1 200")
    );
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

/// SDV for independent distributions launched on one runtime.
#[tokio::test]
async fn sdv_concurrent_service_starts_keep_provider_and_storage_key_local() {
    let plain_dir = tempfile::tempdir().unwrap();
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let profile = required_profile();
    let plain_path = plain_dir.path().canonicalize().unwrap();
    let first_provider = Arc::new(FakeProvider::new("fixture", "first-distribution"));
    let second_provider = Arc::new(FakeProvider::new("fixture", "second-distribution"));
    let extension = |provider: &Arc<FakeProvider>, key| {
        PlatformLoginExtension::with_login_provider(provider.clone())
            .with_platform_login_storage_key(PlatformLoginStorageKey::new([key; 32]).unwrap())
    };
    let (plain, first, second) = tokio::join!(
        LocalService::open(&plain_path, loopback(), "local-test-launcher"),
        open(first_dir.path(), &profile, extension(&first_provider, 31)),
        open(second_dir.path(), &profile, extension(&second_provider, 47)),
    );
    let plain = plain.unwrap();
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first_provider.probes.load(Ordering::SeqCst), 1);
    assert_eq!(second_provider.probes.load(Ordering::SeqCst), 1);

    let scope = LoginScope::global();
    let caller = LoginCaller::new("terminal").unwrap();
    let plain_login = plain.platform_login().unwrap();
    let first_login = first.platform_login().unwrap();
    let second_login = second.platform_login().unwrap();
    assert!(!plain_login.status(&scope).await.unwrap().provider_available);
    assert_eq!(
        plain_login.begin(&caller, &scope).await,
        Err(LoginError::ProviderUnavailable)
    );
    let LoginProgress::AwaitingUser { attempt_id, .. } =
        first_login.begin(&caller, &scope).await.unwrap()
    else {
        panic!("first distribution did not start authorization");
    };
    let (cancelled, signed_in) = tokio::join!(
        first_login.cancel(&caller, &scope, &attempt_id),
        complete(&second_login)
    );
    assert_eq!(
        cancelled.unwrap(),
        LoginProgress::Terminal(LoginTerminal::Cancelled)
    );
    assert!(first_login.status(&scope).await.unwrap().session.is_none());
    assert_eq!(signed_in, "second-distribution");
    assert_eq!(complete(&first_login).await, "first-distribution");
    first.serve_until(ready(())).await.unwrap();
    assert_eq!(
        first_login.status(&scope).await,
        Err(LoginError::ProviderUnavailable)
    );
    assert_eq!(
        second_login
            .status(&scope)
            .await
            .unwrap()
            .session
            .unwrap()
            .account
            .key
            .subject,
        "second-distribution"
    );
    assert!(!plain_login.status(&scope).await.unwrap().provider_available);
    second.serve_until(ready(())).await.unwrap();
    plain.serve_until(ready(())).await.unwrap();
    drop((first_login, second_login, plain_login));

    for (directory, provider, correct_key, other_key, subject) in [
        (
            first_dir.path(),
            &first_provider,
            31,
            47,
            "first-distribution",
        ),
        (
            second_dir.path(),
            &second_provider,
            47,
            31,
            "second-distribution",
        ),
    ] {
        assert_login_fixture_released_instance_lock(directory, "after orderly shutdown");
        let wrong = open(directory, &profile, extension(provider, other_key))
            .await
            .err()
            .expect("another distribution's key unlocked its store");
        let error = wrong.to_string();
        assert!(
            error.contains("cause: Storage,") || error.contains(&LoginError::Storage.to_string()),
            "wrong storage key must reach credential authentication: {wrong}"
        );
        assert_login_fixture_released_instance_lock(directory, "after rejected storage key");
        let reopened = open(directory, &profile, extension(provider, correct_key))
            .await
            .unwrap();
        assert_eq!(
            reopened
                .platform_login()
                .unwrap()
                .status(&scope)
                .await
                .unwrap()
                .session
                .unwrap()
                .account
                .key
                .subject,
            subject
        );
        reopened.serve_until(ready(())).await.unwrap();
    }
}

fn assert_login_fixture_released_instance_lock(directory: &Path, stage: &str) {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(directory.join("service.lock"))
        .unwrap();
    file.try_lock()
        .unwrap_or_else(|error| panic!("instance lock still held {stage}: {error}"));
}

/// SDV for the required startup gate and transactional replacement.
/// # Brief
/// Reject missing, invalid, unready and timed-out candidates and preserve a working required slot.
#[tokio::test]
async fn sdv_required_provider_must_be_usable() {
    let profile = required_profile();
    let mut bad_api = FakeProvider::new("fixture", "test-user");
    bad_api.manifest.api_major = 2;
    let mut unready = FakeProvider::new("fixture", "test-user");
    unready.readiness = Ok(LoginProviderReadiness::Unavailable);
    let mut broken = FakeProvider::new("fixture", "test-user");
    broken.readiness = Err(LoginError::ProviderUnavailable);
    let mut slow = FakeProvider::new("fixture", "test-user");
    slow.hangs = true;
    let failures = [
        (
            PlatformLoginExtension::default(),
            "no trusted provider bound",
        ),
        (
            composition(Arc::new(FakeProvider::new("mismatch", "test-user"))),
            "provider contract rejected",
        ),
        (composition(Arc::new(bad_api)), "provider contract rejected"),
        (
            composition(Arc::new(unready)),
            "provider activation or readiness failed",
        ),
        (
            composition(Arc::new(broken)),
            "provider activation or readiness failed",
        ),
        (
            composition(Arc::new(slow)),
            "provider activation or readiness failed",
        ),
    ];
    for (composition, reason) in failures {
        let dir = tempfile::tempdir().unwrap();
        let error = open(dir.path(), &profile, composition).await.err().unwrap();
        let detail = error.to_string();
        assert!(
            detail.contains("platform login provider fixture"),
            "{detail}"
        );
        assert!(detail.contains(reason), "{detail}");
    }
    let dir = tempfile::tempdir().unwrap();
    let good = Arc::new(FakeProvider::new("fixture", "approved"));
    let mut service = open(dir.path(), &profile, composition(good.clone()))
        .await
        .unwrap();
    let facade = service.platform_login().unwrap();
    assert!(
        facade
            .status(&LoginScope::global())
            .await
            .unwrap()
            .provider_available
    );
    assert!(
        service
            .replace_platform_login_provider(Some(Arc::new(FakeProvider::new(
                "mismatch", "second"
            ))))
            .await
            .is_err()
    );
    assert!(service.replace_platform_login_provider(None).await.is_err());
    assert_eq!(complete(&facade).await, "approved");
    assert_eq!(good.begins.load(Ordering::SeqCst), 1);
    service.serve_until(ready(())).await.unwrap();
}

/// SDV for launcher credential publication with required platform login.
/// # Brief
/// Refuse startup with no required provider before publishing launcher credentials.
#[tokio::test]
async fn sdv_required_platform_login_precedes_launcher_credential_publication() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let marker = root.join("published.fixture");
    let error = LocalService::open_with_launcher(
        &root,
        loopback(),
        "local-test-launcher",
        &required_profile(),
        codeagent_plugin_extension_management::TrustedKeyRing::default(),
        |_| std::fs::write(&marker, "published"),
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("no trusted provider bound"));
    assert!(!marker.exists());
}

/// SDV for the same held facade across a provider gap and remount.
/// # Brief
/// Confirm the outgoing provider receives no more calls and the existing facade routes to B.
#[tokio::test]
async fn sdv_same_facade_observes_replaced_provider() {
    let dir = tempfile::tempdir().unwrap();
    let first = Arc::new(FakeProvider::new("fixture-a", "test-a"));
    let second = Arc::new(FakeProvider::new("fixture-b", "test-b"));
    let mut service = open(dir.path(), &Profile::default(), composition(first.clone()))
        .await
        .unwrap();
    let facade = service.platform_login().unwrap();
    let scope = LoginScope::global();
    service.replace_platform_login_provider(None).await.unwrap();
    assert!(matches!(
        facade
            .begin(&LoginCaller::new("terminal").unwrap(), &scope)
            .await,
        Err(LoginError::ProviderUnavailable)
    ));
    service
        .replace_platform_login_provider(Some(second.clone()))
        .await
        .unwrap();
    assert_eq!(complete(&facade).await, "test-b");
    assert_eq!(first.begins.load(Ordering::SeqCst), 0);
    assert_eq!(second.begins.load(Ordering::SeqCst), 1);
    service.serve_until(ready(())).await.unwrap();
    assert!(facade.logout(&scope).await.is_err());
    // A facade can survive shutdown without keeping the directory lock.
    let fresh = open(dir.path(), &Profile::default(), composition(second))
        .await
        .unwrap();
    fresh.serve_until(ready(())).await.unwrap();
}

/// SDV for candidate failure and an outgoing poll that finishes after the slot changes.
#[tokio::test]
async fn sdv_provider_replacement_fences_old_poll_and_cli_uses_new_provider() {
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(PollGate::default());
    let mut first = FakeProvider::new("fixture-a", "test-a");
    first.poll_gate = Some(gate.clone());
    let first = Arc::new(first);
    let old_provider = Arc::downgrade(&first);
    let mut service = open(
        directory.path(),
        &Profile::default(),
        composition(first.clone()),
    )
    .await
    .unwrap();
    let facade = service.platform_login().unwrap();
    let tree = service
        .native_plugin_loader()
        .unwrap()
        .configuration()
        .unwrap();
    let original = tree.live().fiber("platform-login-provider-1").unwrap();
    let scope = LoginScope::global();
    let caller = LoginCaller::new("terminal").unwrap();
    let mut rejected = FakeProvider::new("unavailable", "rejected");
    rejected.readiness = Ok(LoginProviderReadiness::Unavailable);
    assert!(
        service
            .replace_platform_login_provider(Some(Arc::new(rejected)))
            .await
            .is_err()
    );
    assert!(facade.status(&scope).await.unwrap().provider_available);
    tree.settle().await.unwrap();
    assert!(tree.store("platform-login-provider-2").is_none());
    assert_eq!(
        tree.live().fiber("platform-login-provider-1").unwrap().id(),
        original.id()
    );

    let LoginProgress::AwaitingUser {
        attempt_id,
        interaction,
    } = facade.begin(&caller, &scope).await.unwrap()
    else {
        panic!("the original provider no longer handles login after candidate failure");
    };
    let poll_facade = facade.clone();
    let outgoing = tokio::spawn(async move {
        tokio::time::sleep(interaction.poll_interval).await;
        poll_facade
            .poll(&caller, &LoginScope::global(), &attempt_id)
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified())
        .await
        .unwrap();
    let second = Arc::new(FakeProvider::new("fixture-b", "test-b"));
    service
        .replace_platform_login_provider(Some(second.clone()))
        .await
        .unwrap();
    assert!(tree.store("platform-login-provider-1").is_some());
    assert!(tree.store("platform-login-provider-3").is_some());
    // A draining request must not block another Loader update.
    tokio::time::timeout(
        Duration::from_secs(2),
        service.replace_platform_login_provider(Some(second)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(tree.store("platform-login-provider-4").is_some());
    assert_eq!(complete(&facade).await, "test-b");
    gate.release.notify_one();
    assert_eq!(outgoing.await.unwrap(), Err(LoginError::StaleResult));
    let session = facade.status(&scope).await.unwrap().session.unwrap();
    assert_eq!(session.account.key.subject, "test-b");
    assert_eq!(session.login_version, 1);
    assert_eq!(first.begins.load(Ordering::SeqCst), 1);
    drop(first);
    drop(original);
    tokio::time::timeout(Duration::from_secs(2), async {
        while tree.store("platform-login-provider-1").is_some() || old_provider.upgrade().is_some()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("retired Loader inputs must release the outgoing provider");
    service.serve_until(ready(())).await.unwrap();
    assert!(tree.live().fiber("platform-login").is_none());
    assert!(tree.live().fiber("platform-login-provider-4").is_none());

    for (command, login_version) in [("status", 1_u64), ("login", 2_u64), ("status", 2_u64)] {
        let output = fixture_cli(directory.path(), command)
            .env("CORE_PLATFORM_LOGIN_TEST_PROVIDER", "replacement")
            .output()
            .unwrap();
        assert!(output.status.success());
        let envelope = json_lines(&output.stdout).pop().unwrap();
        assert_eq!(envelope["command_id"], format!("auth.{command}"));
        assert_eq!(envelope["data"]["session"]["login_version"], login_version);
        assert_eq!(
            envelope["data"]["session"]["account"]["key"]["provider_id"],
            "fixture-b"
        );
        assert_eq!(
            envelope["data"]["session"]["account"]["key"]["subject"],
            "test-b"
        );
    }
}

#[tokio::test]
async fn cancelled_login_candidate_is_removed_without_stopping_the_active_provider() {
    let directory = tempfile::tempdir().unwrap();
    let mut service = open(
        directory.path(),
        &Profile::default(),
        composition(Arc::new(FakeProvider::new("fixture-a", "original"))),
    )
    .await
    .unwrap();
    let facade = service.platform_login().unwrap();
    let tree = service
        .native_plugin_loader()
        .unwrap()
        .configuration()
        .unwrap();
    let mut candidate = FakeProvider::new("fixture-b", "cancelled");
    candidate.readiness_delay = Duration::from_millis(100);
    let candidate = Arc::new(candidate);
    let weak = Arc::downgrade(&candidate);
    {
        let mut replacement =
            Box::pin(service.replace_platform_login_provider(Some(candidate.clone())));
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::select! {
                result = &mut replacement => panic!("candidate completed before cancellation: {result:?}"),
                _ = async {
                    while candidate.probes.load(Ordering::SeqCst) == 0 {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
        }).await.unwrap();
    }
    drop(candidate);
    tokio::time::timeout(Duration::from_secs(2), async {
        while weak.upgrade().is_some() || tree.store("platform-login-provider-2").is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancellation must remove a create that finishes after its caller returns");
    assert_eq!(complete(&facade).await, "original");
    service
        .replace_platform_login_provider(Some(Arc::new(FakeProvider::new(
            "fixture-c",
            "replacement",
        ))))
        .await
        .unwrap();
    assert_eq!(complete(&facade).await, "replacement");
    service.serve_until(ready(())).await.unwrap();
}

/// SDV for credential corruption with optional and required startup profiles.
#[tokio::test]
async fn sdv_optional_credential_storage_failure_is_isolated() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("platform-login.v1.sealed");
    let corrupt = b"sealed fixture with an invalid header";
    std::fs::write(&path, corrupt).unwrap();
    let provider = Arc::new(FakeProvider::new("fixture", "test-user"));
    let optional = open(
        directory.path(),
        &Profile::default(),
        composition(provider.clone()),
    )
    .await
    .unwrap();
    let facade = optional.platform_login().unwrap();
    let scope = LoginScope::global();
    assert!(optional.device_credentials().is_some());
    assert_eq!(facade.status(&scope).await, Err(LoginError::Storage));
    assert_eq!(
        facade
            .begin(&LoginCaller::new("storage-test").unwrap(), &scope)
            .await,
        Err(LoginError::Storage)
    );
    assert_eq!(facade.logout(&scope).await, Err(LoginError::Storage));
    assert_eq!(provider.probes.load(Ordering::SeqCst), 0);
    assert_eq!(provider.begins.load(Ordering::SeqCst), 0);
    optional.serve_until(ready(())).await.unwrap();
    assert!(
        open(directory.path(), &required_profile(), composition(provider))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), corrupt);
}

/// SDV for local status with no provider, a pinned provider, and an active authority.
#[tokio::test]
async fn sdv_provider_binding_limits_offline_and_active_status() {
    let directory = tempfile::tempdir().unwrap();
    let original = Arc::new(FakeProvider::new("feishu", "original-user"));
    let scope = LoginScope::global();
    let mut service = open(
        directory.path(),
        &Profile::default(),
        composition(original.clone()),
    )
    .await
    .unwrap();
    let facade = service.platform_login().unwrap();
    assert_eq!(complete(&facade).await, "original-user");
    let mut new_authority = FakeProvider::new("feishu", "different-authority-user");
    new_authority.manifest.authority = "https://intranet.example.invalid".into();
    service
        .replace_platform_login_provider(Some(Arc::new(new_authority)))
        .await
        .unwrap();
    let selected = facade.status(&scope).await.unwrap();
    assert!(selected.provider_available);
    assert!(selected.session.is_none());
    service.replace_platform_login_provider(None).await.unwrap();
    let offline = facade.status(&scope).await.unwrap();
    assert!(!offline.provider_available);
    assert_eq!(
        offline.session.unwrap().account.key.subject,
        "original-user"
    );
    service.serve_until(ready(())).await.unwrap();

    let restored = open(directory.path(), &Profile::default(), composition(original))
        .await
        .unwrap();
    let status = restored
        .platform_login()
        .unwrap()
        .status(&scope)
        .await
        .unwrap();
    assert!(status.provider_available);
    assert_eq!(status.session.unwrap().account.key.subject, "original-user");
    restored.serve_until(ready(())).await.unwrap();

    let policy = Profile::from_yaml(
        "pinned offline provider",
        "security:\n  platform_login:\n    expected_provider_id: intranet\n",
    )
    .unwrap();
    let pinned = open(directory.path(), &policy, empty_composition())
        .await
        .unwrap();
    let status = pinned
        .platform_login()
        .unwrap()
        .status(&scope)
        .await
        .unwrap();
    assert!(!status.provider_available);
    assert!(status.session.is_none());
    pinned.serve_until(ready(())).await.unwrap();
}

/// SDV for the readiness boundary.
/// # Brief
/// Open a required provider and observe probe success without authorizing a user.
#[tokio::test]
async fn sdv_readiness_does_not_start_user_authorization() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new("fixture", "test-user"));
    let service = open(
        dir.path(),
        &required_profile(),
        composition(provider.clone()),
    )
    .await
    .unwrap();
    assert_eq!(provider.probes.load(Ordering::SeqCst), 1);
    assert_eq!(provider.begins.load(Ordering::SeqCst), 0);
    assert!(
        service
            .platform_login()
            .unwrap()
            .status(&LoginScope::global())
            .await
            .unwrap()
            .session
            .is_none()
    );
    service.serve_until(ready(())).await.unwrap();
}

/// SDV for the offline command's instance lock.
/// # Brief
/// Hold a normal service instance open, run status and logout, then verify the lock remains held.
#[tokio::test]
async fn sdv_cli_respects_running_instance_lock() {
    let directory = tempfile::tempdir().unwrap();
    let service = open(
        directory.path(),
        &Profile::default(),
        composition(Arc::new(FakeProvider::new("fixture", "locked-user"))),
    )
    .await
    .unwrap();
    let login = service.platform_login().unwrap();
    assert_eq!(complete(&login).await, "locked-user");
    for command in ["status", "logout"] {
        let child = invoke_cli(directory.path(), command);
        assert_eq!(child.status.code(), Some(2));
        let error = json_lines(&child.stdout).pop().unwrap();
        assert_eq!(error["error"]["code"], "cli.execution_failed");
        assert_eq!(
            error["error"]["message"],
            "platform login data directory is already in use"
        );
    }
    let session = login
        .status(&LoginScope::global())
        .await
        .unwrap()
        .session
        .unwrap();
    assert_eq!(session.account.key.subject, "locked-user");
    service.serve_until(ready(())).await.unwrap();
}

/// SDV for CLI output and persisted state.
/// # Brief
/// Invoke the real async CLI dispatcher from a subprocess fixture across login, status, and logout.
#[test]
fn sdv_fake_provider_completes_native_cli_roundtrip() {
    let directory = tempfile::tempdir().unwrap();
    let execute = |command: &str| {
        let child = invoke_cli(directory.path(), command);
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        for output in [&child.stdout, &child.stderr] {
            let output = String::from_utf8_lossy(output);
            assert!(!output.contains(FIXTURE_CREDENTIAL));
            assert!(!output.contains(FIXTURE_ATTEMPT));
        }
        let envelopes = json_lines(&child.stdout);
        assert_eq!(envelopes.len(), 1);
        let result = envelopes.into_iter().next().unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["command_id"], format!("auth.{command}"));
        (result["data"].clone(), json_lines(&child.stderr))
    };
    let (login, progress) = execute("login");
    assert_eq!(progress.len(), 1);
    assert_eq!(progress[0]["status"], "awaiting_user");
    assert_eq!(progress[0]["verification_url"], VERIFICATION_URL);
    assert_eq!(progress[0]["user_code"], "A232");
    assert_eq!(login["status"], "authenticated");
    assert_eq!(login["session"]["account"]["key"]["subject"], "cli-user");
    let (status, _) = execute("status");
    assert_eq!(status["session"]["account"]["key"]["subject"], "cli-user");
    let alias = fixture_cli(directory.path(), "status")
        .env("CORE_PLATFORM_LOGIN_TEST_GROUP", "platform-login")
        .output()
        .unwrap();
    assert!(alias.status.success());
    let alias = json_lines(&alias.stdout).pop().unwrap();
    assert_eq!(alias["command_id"], "platform-login.status");
    assert_eq!(alias["data"], status);
    let (logout, _) = execute("logout");
    assert_eq!(logout["status"], "logged_out");
    assert_eq!(logout["remote"], "revoked");
    assert_eq!(logout["had_session"], true);
    assert!(execute("status").0["session"].is_null());
}

/// SDV for a real CLI process with no trusted provider bound.
#[test]
fn sdv_auth_login_without_provider_leaves_public_status_signed_out() {
    let directory = tempfile::tempdir().unwrap();
    let execute = |verb| {
        fixture_cli(directory.path(), verb)
            .env("CORE_PLATFORM_LOGIN_TEST_PROVIDER", "none")
            .output()
            .unwrap()
    };
    let failed = execute("login");
    assert_ne!(failed.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&failed.stderr).contains(VERIFICATION_URL));
    let failure = json_lines(&failed.stdout).pop().unwrap();
    assert_eq!(
        failure["error"]["message"],
        "platform login provider unavailable"
    );
    let status = execute("status");
    assert!(status.status.success());
    let status = json_lines(&status.stdout).pop().unwrap();
    assert_eq!(status["command_id"], "auth.status");
    assert_eq!(
        status["data"],
        serde_json::json!({"provider_available": false, "session": null})
    );
    assert!(!directory.path().join("platform-login.v1.sealed").exists());
    assert!(!directory.path().join("db").exists());
}

/// SDV for login policy shared by the server and one-shot CLI in the same data directory.
#[tokio::test]
async fn sdv_auth_cli_honors_persisted_provider_pin() {
    use codeagent_plugin_session_management::storage::SqliteStore;

    let directory = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new("fixture", "pinned-account"));
    let service = open(directory.path(), &required_profile(), composition(provider))
        .await
        .unwrap();
    let facade = service.platform_login().unwrap();
    assert_eq!(complete(&facade).await, "pinned-account");
    service.serve_until(ready(())).await.unwrap();

    let snapshot_path = directory.path().join("db/codeagent.sqlite");
    let active = SqliteStore::read_existing_active_profile(&snapshot_path)
        .unwrap()
        .unwrap();
    let sealed_path = directory.path().join("platform-login.v1.sealed");
    let committed = std::fs::read(&sealed_path).unwrap();
    let invoke = |verb| {
        let mut child = fixture_cli(directory.path(), verb);
        child.env("CORE_PLATFORM_LOGIN_TEST_PROVIDER", "replacement");
        child
    };

    let without_override = invoke("login").output().unwrap();
    assert_eq!(without_override.status.code(), Some(2));
    let failure = json_lines(&without_override.stdout).pop().unwrap();
    assert!(
        failure["error"]["message"]
            .as_str()
            .unwrap()
            .contains("provider contract rejected")
    );
    assert!(!String::from_utf8_lossy(&without_override.stderr).contains(VERIFICATION_URL));

    let proposed = directory.path().join("cli-profile.yaml");
    for (yaml, field) in [
        (
            "security:\n  platform_login:\n    mode: optional\n    expected_provider_id: fixture\n",
            "security.platform_login.mode",
        ),
        (
            "security:\n  platform_login:\n    mode: required\n    expected_provider_id: fixture-b\n",
            "security.platform_login.expected_provider_id",
        ),
    ] {
        std::fs::write(&proposed, yaml).unwrap();
        let weaker = invoke("login")
            .env("CORE_PLATFORM_LOGIN_TEST_PROFILE", &proposed)
            .output()
            .unwrap();
        assert_eq!(weaker.status.code(), Some(2));
        let failure = json_lines(&weaker.stdout).pop().unwrap();
        assert!(
            failure["error"]["message"]
                .as_str()
                .unwrap()
                .contains(field)
        );
        assert!(!String::from_utf8_lossy(&weaker.stderr).contains(VERIFICATION_URL));
    }

    let status = invoke("status").output().unwrap();
    assert!(status.status.success());
    let status = json_lines(&status.stdout).pop().unwrap();
    assert_eq!(status["data"]["provider_available"], false);
    let account = &status["data"]["session"]["account"]["key"];
    assert_eq!(account["provider_id"], "fixture");
    assert_eq!(account["subject"], "pinned-account");
    assert_eq!(
        SqliteStore::read_existing_active_profile(&snapshot_path).unwrap(),
        Some(active)
    );
    assert_eq!(std::fs::read(sealed_path).unwrap(), committed);
}

/// SDV for refusing an explicit Profile backed by a FIFO.
/// # Brief
/// Close a CLI with a writerless FIFO promptly and leave the data directory untouched.
#[cfg(unix)]
#[test]
fn sdv_auth_cli_rejects_fifo_profile_without_taking_the_instance_lock() {
    use std::{
        os::unix::fs::symlink,
        process::{Command, Stdio},
        thread,
        time::Instant,
    };

    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("data");
    let fifo = directory.path().join("profile.fifo");
    let alias = directory.path().join("profile.yaml");
    assert!(
        Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    symlink(&fifo, &alias).unwrap();
    for profile in [fifo, alias] {
        let mut reader = fixture_cli(&data_dir, "status")
            .env("CORE_PLATFORM_LOGIN_TEST_PROFILE", profile)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reader.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = reader.kill();
                let _ = reader.wait();
                panic!("the CLI waited for a FIFO writer while reading its Profile");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = reader.wait_with_output().unwrap();
        assert_login_rejected(&output, "profile must be a regular file");
        assert!(!data_dir.join("service.lock").exists());
    }
}

/// SDV for loading ordinary YAML through a profile symlink.
#[cfg(unix)]
#[test]
fn sdv_auth_cli_accepts_profile_symlink_to_regular_yaml() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("profile.yaml");
    let alias = directory.path().join("alias.yaml");
    std::fs::write(&profile, "{}\n").unwrap();
    std::os::unix::fs::symlink(&profile, &alias).unwrap();
    let output = fixture_cli(&directory.path().join("data"), "status")
        .env("CORE_PLATFORM_LOGIN_TEST_PROFILE", &alias)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(json_lines(&output.stdout)[0]["command_id"], "auth.status");
}

const MATCHING_LOGIN_POLICY: &str =
    "security:\n  platform_login:\n    mode: required\n    expected_provider_id: fixture\n";
const SLOW_LOGIN_PROBE_MILLIS: u64 = 2_000;

async fn persist_login_probe_deadline(directory: &Path, seconds: u64) {
    let mut profile = required_profile();
    profile.runtime.health_probe_deadline_seconds = seconds;
    let provider = composition(Arc::new(FakeProvider::new("fixture", "pinned-account")));
    open(directory, &profile, provider)
        .await
        .unwrap()
        .serve_until(ready(()))
        .await
        .unwrap();
}

fn login_with_probe_delay(
    directory: &Path,
    explicit_yaml: Option<&str>,
    readiness_delay_millis: u64,
) -> std::process::Output {
    let mut child = fixture_cli(directory, "login");
    child.env(
        "CORE_PLATFORM_LOGIN_TEST_READINESS_DELAY_MS",
        readiness_delay_millis.to_string(),
    );
    if let Some(yaml) = explicit_yaml {
        let profile = directory.join("cli-probe-profile.yaml");
        std::fs::write(&profile, yaml).unwrap();
        child.env("CORE_PLATFORM_LOGIN_TEST_PROFILE", profile);
    }
    child.output().unwrap()
}

fn assert_login_rejected(output: &std::process::Output, reason: &str) {
    let envelope = json_lines(&output.stdout).pop().unwrap();
    assert_eq!(output.status.code(), Some(2), "response: {envelope}");
    assert_eq!(envelope["error"]["code"], "cli.execution_failed");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap()
            .contains(reason),
        "response: {envelope}"
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains(VERIFICATION_URL));
}

/// SDV for the default CLI inheriting the server's committed probe deadline.
#[tokio::test]
async fn sdv_auth_login_inherits_committed_probe_deadline() {
    let directory = tempfile::tempdir().unwrap();
    persist_login_probe_deadline(directory.path(), 1).await;
    let output = login_with_probe_delay(directory.path(), None, SLOW_LOGIN_PROBE_MILLIS);
    assert_login_rejected(&output, "provider activation or readiness failed");
}

/// SDV for inheriting the committed probe deadline when YAML specifies another runtime field.
#[tokio::test]
async fn sdv_auth_login_inherits_committed_probe_deadline_when_yaml_omits_it() {
    let directory = tempfile::tempdir().unwrap();
    persist_login_probe_deadline(directory.path(), 1).await;
    let yaml = format!("runtime:\n  turn_deadline_seconds: 60\n{MATCHING_LOGIN_POLICY}");
    let output = login_with_probe_delay(directory.path(), Some(&yaml), SLOW_LOGIN_PROBE_MILLIS);
    assert_login_rejected(&output, "provider activation or readiness failed");
}

/// SDV for accepting a stricter explicit timeout and applying it to the selected provider.
#[tokio::test]
async fn sdv_auth_login_applies_an_explicit_stricter_probe_deadline() {
    let directory = tempfile::tempdir().unwrap();
    persist_login_probe_deadline(directory.path(), 4).await;
    let yaml = format!("runtime:\n  health_probe_deadline_seconds: 1\n{MATCHING_LOGIN_POLICY}");
    let slow = login_with_probe_delay(directory.path(), Some(&yaml), SLOW_LOGIN_PROBE_MILLIS);
    assert_login_rejected(&slow, "provider activation or readiness failed");

    let ready = login_with_probe_delay(directory.path(), Some(&yaml), 0);
    let envelope = json_lines(&ready.stdout).pop().unwrap();
    assert!(ready.status.success(), "response: {envelope}");
    assert_eq!(envelope["command_id"], "auth.login");
    assert_eq!(envelope["data"]["status"], "authenticated");
}

/// SDV for rejecting an explicit timeout that weakens the committed security policy.
#[tokio::test]
async fn sdv_auth_login_rejects_an_explicit_weaker_probe_deadline() {
    let directory = tempfile::tempdir().unwrap();
    persist_login_probe_deadline(directory.path(), 1).await;
    let yaml = format!("runtime:\n  health_probe_deadline_seconds: 4\n{MATCHING_LOGIN_POLICY}");
    let output = login_with_probe_delay(directory.path(), Some(&yaml), 0);
    assert_login_rejected(&output, "runtime.health_probe_deadline_seconds");
    assert!(!directory.path().join("platform-login.v1.sealed").exists());
}

fn invoke_cli(directory: &Path, command: &str) -> std::process::Output {
    fixture_cli(directory, command).output().unwrap()
}

fn fixture_cli(directory: &Path, command: &str) -> std::process::Command {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "fixture_platform_login_cli",
            "--nocapture",
            "--ignored",
        ])
        .env("CORE_PLATFORM_LOGIN_TEST_COMMAND", command)
        .env("CORE_PLATFORM_LOGIN_TEST_DIRECTORY", directory);
    child
}

fn json_lines(output: &[u8]) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

struct LoginServiceChild(std::process::Child);

impl LoginServiceChild {
    async fn wait(&mut self) -> std::process::ExitStatus {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(status) = self.0.try_wait().unwrap() {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("login fixture service did not exit")
    }
}

impl Drop for LoginServiceChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// SDV for both native service routes of a distribution's CLI.
#[tokio::test]
async fn sdv_distribution_cli_starts_required_native_service_with_its_extension() {
    assert_required_service_with_extension("native-service", 1).await;
    assert_required_service_with_extension("registered-serve", 2).await;
}

async fn assert_required_service_with_extension(route: &str, missing_provider_exit: i32) {
    use std::{
        io::{BufRead, BufReader, Read},
        process::Stdio,
    };

    const BEARER: &str = "native-service-fixture-bearer";
    let profile_dir = tempfile::tempdir().unwrap();
    let profile = profile_dir.path().join("required.yml");
    std::fs::write(&profile, REQUIRED_PROFILE_YAML).unwrap();
    let command = |data: &Path| {
        let mut command = fixture_cli(data, route);
        command
            .env("CORE_PLATFORM_LOGIN_TEST_PROFILE", &profile)
            .env("CODEAGENT_BEARER_TOKEN", BEARER);
        command
    };

    let default_dir = tempfile::tempdir().unwrap();
    let mut default = LoginServiceChild(
        command(default_dir.path())
            .env("CORE_PLATFORM_LOGIN_TEST_PROVIDER", "none")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    assert_eq!(default.wait().await.code(), Some(missing_provider_exit));
    let mut error = String::new();
    default
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(error.contains("no trusted provider bound"), "{error}");

    let custom_dir = tempfile::tempdir().unwrap();
    // Seed an existing account so successful startup requires the extension's storage key too.
    let seeded = open(
        custom_dir.path(),
        &required_profile(),
        composition(Arc::new(FakeProvider::new("fixture", "seeded-cli-user"))),
    )
    .await
    .unwrap();
    assert_eq!(
        complete(&seeded.platform_login().unwrap()).await,
        "seeded-cli-user"
    );
    seeded.serve_until(ready(())).await.unwrap();

    let mut custom = LoginServiceChild(
        command(custom_dir.path())
            .env("CORE_PLATFORM_LOGIN_TEST_PROVIDER", "fixture")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = custom.0.stdout.take().unwrap();
    let (listening, address) = oneshot::channel();
    let registered = route == "registered-serve";
    let reader = tokio::task::spawn_blocking(move || {
        let mut stdout = BufReader::new(stdout);
        let address = stdout
            .by_ref()
            .lines()
            .map_while(Result::ok)
            .find_map(|line| {
                if registered {
                    let ready = serde_json::from_str::<serde_json::Value>(&line).ok()?;
                    if ready["type"] != "codeagent.server.ready" {
                        return None;
                    }
                    return ready["base_url"]
                        .as_str()?
                        .strip_prefix("http://")?
                        .parse()
                        .ok();
                }
                line.strip_prefix("CodeAgent listening on http://")?
                    .parse()
                    .ok()
            });
        let _ = listening.send(address);
        let _ = io::copy(&mut stdout, &mut io::sink());
    });
    let timeout = Duration::from_secs(10);
    let address = tokio::time::timeout(timeout, address)
        .await
        .expect("custom service did not publish a listener")
        .unwrap()
        .expect("custom service exited before publishing a listener");
    let health = tokio::time::timeout(timeout, get(address, "/health", ""))
        .await
        .unwrap();
    assert!(health.starts_with("HTTP/1.1 200"));
    if cfg!(unix) && registered {
        let signaled = std::process::Command::new("kill")
            .args(["-INT", &custom.0.id().to_string()])
            .status()
            .unwrap();
        assert!(signaled.success());
    } else {
        let headers =
            format!("Authorization: Bearer {BEARER}\r\nContent-Type: application/json\r\n");
        let response = tokio::time::timeout(
            timeout,
            request(
                address,
                "POST",
                "/api/v1/status/stop",
                &headers,
                r#"{"confirm":true}"#,
            ),
        )
        .await
        .unwrap();
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    }
    assert!(custom.wait().await.success());
    reader.await.unwrap();
}

/// Child entry for exercising the CLI with an injected provider and captured stdout.
#[tokio::test]
#[ignore = "invoked by the subprocess coverage"]
async fn fixture_platform_login_cli() {
    let Some(command) = std::env::var_os("CORE_PLATFORM_LOGIN_TEST_COMMAND") else {
        return;
    };
    let dir = std::env::var_os("CORE_PLATFORM_LOGIN_TEST_DIRECTORY").unwrap();
    let choice = std::env::var("CORE_PLATFORM_LOGIN_TEST_PROVIDER").unwrap_or_default();
    let mut provider = match choice.as_str() {
        "replacement" => FakeProvider::new("fixture-b", "test-b"),
        _ => FakeProvider::new("fixture", "cli-user"),
    };
    if let Ok(delay) = std::env::var("CORE_PLATFORM_LOGIN_TEST_READINESS_DELAY_MS") {
        provider.readiness_delay = Duration::from_millis(delay.parse().unwrap());
    }
    #[cfg(unix)]
    {
        provider.interrupt_on_verified_begin = choice == "instant-interrupt";
    }
    if let Ok(delay) = std::env::var("CORE_PLATFORM_LOGIN_TEST_INTERRUPT_DELAY") {
        provider.cancellation = Some((
            Path::new(&dir).join("cancelled.fixture"),
            Duration::from_millis(delay.parse().unwrap()),
        ));
    }
    if command == "native-service" || command == "registered-serve" {
        let profile = std::env::var_os("CORE_PLATFORM_LOGIN_TEST_PROFILE").unwrap();
        let args = if command == "registered-serve" {
            vec![
                "serve".into(),
                "--config-dir".into(),
                dir,
                "--port".into(),
                "0".into(),
                "--settings".into(),
                profile,
                "--token".into(),
                std::env::var_os("CODEAGENT_BEARER_TOKEN").unwrap(),
            ]
        } else {
            vec![
                "--data-dir".into(),
                dir,
                "--bind".into(),
                "127.0.0.1:0".into(),
                "--disable-update".into(),
                "--profile".into(),
                profile,
            ]
        };
        let extension = if choice == "none" {
            PlatformLoginExtension::default()
        } else {
            composition(Arc::new(provider))
        };
        match platform_login::run(args, extension).await {
            Ok(code) => std::process::exit(i32::from(code)),
            Err(error) => {
                eprintln!("CodeAgent service error: {error}");
                std::process::exit(1);
            }
        }
    }
    let mut args = vec![
        OsString::from("--output-format=json"),
        std::env::var_os("CORE_PLATFORM_LOGIN_TEST_GROUP").unwrap_or_else(|| "auth".into()),
        command,
        OsString::from("--data-dir"),
        dir,
    ];
    if let Some(profile) = std::env::var_os("CORE_PLATFORM_LOGIN_TEST_PROFILE") {
        args.extend(["--profile".into(), profile]);
    }
    let composition = if choice == "none" {
        empty_composition()
    } else {
        composition(Arc::new(provider))
    };
    let code = platform_login::run(args, composition).await.unwrap();
    std::process::exit(i32::from(code));
}

/// SDV for a process signal during provider authorization.
/// # Brief
/// Send SIGINT after the user action is visible and verify provider cancellation before exit.
#[cfg(unix)]
#[test]
fn sdv_sigint_cancels_pending_platform_login() {
    interrupted_cli("300", true);
}

/// SDV for a process signal with an unresponsive cancel backend.
/// # Brief
/// Confirm cancellation is requested and bounded even when the provider does not finish.
#[cfg(unix)]
#[test]
fn sdv_sigint_bounds_unresponsive_provider_cancellation() {
    interrupted_cli("3000", false);
}

/// SDV for a committed result from an initial authorization interrupted by SIGINT.
///
/// # Brief
/// Deliver SIGINT from inside the provider before the immediate authentication
/// result is available. The CLI reports the same completed account that status reads.
#[cfg(unix)]
#[test]
fn sdv_sigint_preserves_initial_authenticated_result() {
    let directory = tempfile::tempdir().unwrap();
    let result = fixture_cli(directory.path(), "login")
        .env("CORE_PLATFORM_LOGIN_TEST_PROVIDER", "instant-interrupt")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!String::from_utf8_lossy(&result.stderr).contains("awaiting_user"));
    let login = json_lines(&result.stdout).pop().unwrap();
    assert_eq!(login["command_id"], "auth.login");
    assert_eq!(login["data"]["status"], "authenticated");
    assert_eq!(
        login["data"]["session"]["account"]["key"]["subject"],
        "cli-user"
    );
    let status = invoke_cli(directory.path(), "status");
    assert!(status.status.success());
    let status = json_lines(&status.stdout).pop().unwrap();
    assert_eq!(status["data"]["session"], login["data"]["session"]);
}

#[cfg(unix)]
fn interrupted_cli(provider_delay_ms: &str, cancellation_completes: bool) {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::Instant,
    };

    let directory = tempfile::tempdir().unwrap();
    let mut child = fixture_cli(directory.path(), "login")
        .env(
            "CORE_PLATFORM_LOGIN_TEST_INTERRUPT_DELAY",
            provider_delay_ms,
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (pending, received) = mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let result = reader.read_line(&mut line).map(|_| line);
        let _ = pending.send(result);
        io::copy(&mut reader, &mut io::sink()).unwrap();
    });
    let visible = received
        .recv_timeout(Duration::from_secs(10))
        .ok()
        .and_then(Result::ok)
        .and_then(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
        .is_some_and(|data| data["status"] == "awaiting_user");
    if !visible {
        let _ = child.kill();
        let _ = child.wait();
        panic!("the CLI did not display the browser action before SIGINT");
    }
    let started = Instant::now();
    let signaled = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the CLI did not exit after SIGINT");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    reader.join().unwrap();
    assert!(signaled.success());
    assert_eq!(output.status.code(), Some(2));
    assert!(started.elapsed() < Duration::from_millis(2500));
    assert!(directory.path().join("cancelled.started").is_file());
    assert_eq!(
        directory.path().join("cancelled.fixture").is_file(),
        cancellation_completes
    );
    let result = json_lines(&output.stdout).pop().unwrap();
    assert_eq!(result["error"]["code"], "cli.execution_failed");
    assert_eq!(
        result["error"]["message"],
        if cancellation_completes {
            "platform login cancelled"
        } else {
            "platform login outcome is unknown. Check auth status."
        }
    );
    let status = invoke_cli(directory.path(), "status");
    assert!(status.status.success());
    assert!(json_lines(&status.stdout).pop().unwrap()["data"]["session"].is_null());
}

/// SDV for independent Core transport authentication.
/// # Brief
/// Commit a provider credential then contrast its rejection with enrolled device and browser tokens.
#[tokio::test]
async fn sdv_platform_credentials_cannot_authenticate_native_transport() {
    use core_bootstrap::device_credentials::TokenScope;

    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new("fixture", "transport-user"));
    let service = open(dir.path(), &Profile::default(), composition(provider))
        .await
        .unwrap();
    assert_eq!(
        complete(&service.platform_login().unwrap()).await,
        "transport-user"
    );
    let address = service.local_addr().unwrap();
    let origin = format!("http://{address}");
    let manager = service.device_credentials().unwrap();
    manager
        .register_device("desktop", "local-user", "keychain:fixture")
        .unwrap();
    let token = manager
        .issue_token("desktop", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let issuer = manager
        .issue_token(
            "desktop",
            &[TokenScope::Bootstrap, TokenScope::Read],
            Duration::from_secs(60),
        )
        .unwrap();
    let nonce = manager
        .issue_browser_nonce(
            issuer.expose_secret(),
            &origin,
            &[TokenScope::Read],
            Duration::from_secs(60),
        )
        .unwrap()
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    let rejected = format!("Authorization: Bearer {FIXTURE_CREDENTIAL}\r\n");
    assert!(
        get(address, "/api/v1/status", &rejected)
            .await
            .starts_with("HTTP/1.1 401")
    );
    let device = format!("Authorization: Bearer {}\r\n", token.expose_secret());
    assert!(
        get(address, "/api/v1/status", &device)
            .await
            .starts_with("HTTP/1.1 200")
    );
    let headers = format!("Content-Type: application/json\r\nOrigin: {origin}\r\n");
    let body = serde_json::json!({
        "device_id": nonce.device_id,
        "nonce": nonce.expose_secret(),
    })
    .to_string();
    let exchange = request(
        address,
        "POST",
        "/api/v1/auth/browser/redeem",
        &headers,
        &body,
    )
    .await;
    assert!(exchange.starts_with("HTTP/1.1 200"));
    let body = exchange.split_once("\r\n\r\n").unwrap().1;
    let browser: serde_json::Value = serde_json::from_str(body).unwrap();
    let browser_auth = format!(
        "Origin: {origin}\r\nAuthorization: Bearer {}\r\n",
        browser["token"].as_str().unwrap()
    );
    assert!(
        get(address, "/api/v1/status", &browser_auth)
            .await
            .starts_with("HTTP/1.1 200")
    );
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}
