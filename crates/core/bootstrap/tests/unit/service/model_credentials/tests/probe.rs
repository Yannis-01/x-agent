//! 启动装配前和 Provider 退役后禁止发起候选凭据探针。

use super::*;
use codeagent_plugin_model_providers::{LoopbackModelPlugin, LoopbackModelService};
use cordis_rs::{PreparedPlugin, Runtime};
use std::{io::ErrorKind, net::TcpListener};

#[tokio::test]
async fn credential_preview_has_no_raw_model_probe_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None).unwrap();
    let credentials = ModelCredentials::with_vault(
        SqliteStore::open_in_memory().unwrap(),
        provider.clone(),
        Arc::new(tempfile::tempfile().unwrap()),
        Arc::new(MemoryVault::default()),
    );
    // 尚未挂载时，原始 Provider 仅用于计算凭据作用域。
    assert!(matches!(
        credentials.probe(NEW).await,
        Err(Failure::Unavailable)
    ));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(LoopbackModelPlugin, provider).unwrap())
        .await
        .unwrap();
    let live = context.get::<LoopbackModelService>().unwrap();
    credentials
        .bind_probe(live.call(|service, _| service.probe_handle()).unwrap())
        .unwrap();
    fiber.dispose().await.unwrap();

    assert!(matches!(
        credentials.probe(NEW).await,
        Err(Failure::Unavailable)
    ));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[tokio::test]
async fn model_rotation_rejects_old_pending_ticket_and_replays_committed_receipt() {
    let provider =
        LoopbackModelProvider::new("127.0.0.1:8765".parse().unwrap(), "fixture", None).unwrap();
    let vault = Arc::new(MemoryVault::default());
    let credentials = ModelCredentials::with_vault(
        SqliteStore::open_in_memory().unwrap(),
        provider.clone(),
        Arc::new(tempfile::tempfile().unwrap()),
        vault.clone(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let first = context
        .spawn(PreparedPlugin::prepare(LoopbackModelPlugin, provider.clone()).unwrap())
        .await
        .unwrap();
    let probe = context
        .get::<LoopbackModelService>()
        .unwrap()
        .call(|service, _| service.probe_handle())
        .unwrap();
    credentials.bind_probe(probe.clone()).unwrap();
    let command = |id: &str, expected_version| http::Command {
        request_id: id.into(),
        idempotency_key: id.into(),
        expected_version,
        actor: "launcher:local-user".into(),
    };
    assert!(credentials.active_health_bearer().unwrap().is_none());
    assert!(credentials.allows_static_bearer().unwrap());
    let original = command("committed", None);
    let replay = credentials
        .prepare(&original, Zeroizing::new(OLD.into()), probe.clone())
        .unwrap();
    let active = credentials.confirm(&original, &replay).unwrap();
    let pending = command("pending", Some(active.clone()));
    let stale = credentials
        .prepare(&pending, Zeroizing::new(NEW.into()), probe)
        .unwrap();
    first.dispose().await.unwrap();

    let replacement = context
        .spawn(PreparedPlugin::prepare(LoopbackModelPlugin, provider).unwrap())
        .await
        .unwrap();
    credentials
        .bind_probe(
            context
                .get::<LoopbackModelService>()
                .unwrap()
                .call(|service, _| service.probe_handle())
                .unwrap(),
        )
        .unwrap();
    assert!(matches!(
        credentials.confirm(&pending, &stale),
        Err(Failure::Unavailable)
    ));
    assert_eq!(credentials.confirm(&original, &replay).unwrap(), active);
    assert_eq!(
        credentials.active().unwrap().as_deref(),
        Some(active.as_str())
    );
    assert_eq!(vault.0.lock().unwrap().len(), 1);
    assert!(credentials.active_health_bearer().unwrap().is_some());
    assert!(!credentials.allows_static_bearer().unwrap());

    // A revoked or missing secret must not silently restore the static fallback.
    vault.remove(&active).unwrap();
    assert!(matches!(
        credentials.active_health_bearer(),
        Err(ErrorCategory::PermissionDenied)
    ));
    assert!(!credentials.allows_static_bearer().unwrap());
    replacement.dispose().await.unwrap();
}

struct BlockingSaveVault {
    memory: MemoryVault,
    entered: mpsc::UnboundedSender<()>,
    released: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Vault for BlockingSaveVault {
    fn load(&self, version: &str) -> io::Result<Option<Zeroizing<String>>> {
        self.memory.load(version)
    }

    fn save(&self, version: &str, key: &str) -> io::Result<()> {
        self.entered.send(()).map_err(io::Error::other)?;
        self.released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .map_err(io::Error::other)?;
        self.memory.save(version, key)
    }

    fn remove(&self, version: &str) -> io::Result<()> {
        self.memory.remove(version)
    }
}

#[tokio::test]
async fn admitted_model_rotation_finishes_keychain_and_database_commit_after_retirement() {
    let provider =
        LoopbackModelProvider::new("127.0.0.1:8765".parse().unwrap(), "fixture", None).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let probe = mounted_probe(&mut runtime, provider.clone()).await;
    let (entered, mut saving) = mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel();
    let vault = Arc::new(BlockingSaveVault {
        memory: MemoryVault::default(),
        entered,
        released: Mutex::new(released),
    });
    let credentials = Arc::new(ModelCredentials::with_vault(
        SqliteStore::open_in_memory().unwrap(),
        provider,
        Arc::new(tempfile::tempfile().unwrap()),
        vault.clone(),
    ));
    let command = http::Command {
        request_id: "accepted".into(),
        idempotency_key: "accepted".into(),
        expected_version: None,
        actor: "launcher:local-user".into(),
    };
    let proof = credentials
        .prepare(&command, Zeroizing::new(NEW.into()), probe)
        .unwrap();
    let accepted = credentials.clone();
    let confirmation = tokio::task::spawn_blocking(move || accepted.confirm(&command, &proof));
    timeout(Duration::from_secs(3), saving.recv())
        .await
        .unwrap()
        .unwrap();
    runtime.shutdown().await.unwrap();
    release.send(()).unwrap();
    let version = timeout(Duration::from_secs(3), confirmation)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        credentials.active().unwrap().as_deref(),
        Some(version.as_str())
    );
    assert_eq!(vault.load(&version).unwrap().unwrap().as_str(), NEW);
}
