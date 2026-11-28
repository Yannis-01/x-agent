//! 维护闸门覆盖凭据退休的数据库认领与阻塞保险库操作。

use super::*;
use crate::service::credential_jobs::CredentialJobsExt;
use crate::service::{
    access::detached_writes::DetachedWrites,
    builtin_runtime::BuiltinRuntime,
    credential_jobs::{CredentialJobsPlugin, CredentialJobsService},
};

struct BlockingVault {
    memory: MemoryVault,
    removed: mpsc::UnboundedSender<String>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Vault for BlockingVault {
    fn load(&self, version: &str) -> io::Result<Option<Zeroizing<String>>> {
        self.memory.load(version)
    }

    fn save(&self, version: &str, key: &str) -> io::Result<()> {
        self.memory.save(version, key)
    }

    fn remove(&self, version: &str) -> io::Result<()> {
        self.removed
            .send(version.to_owned())
            .map_err(io::Error::other)?;
        self.release
            .lock()
            .unwrap()
            .recv()
            .map_err(io::Error::other)?;
        self.memory.remove(version)
    }
}

#[tokio::test(start_paused = true)]
async fn retirement_waits_for_resume_and_keeps_the_gate_during_vault_removal() {
    let (removed, mut removals) = mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel();
    let vault = Arc::new(BlockingVault {
        memory: MemoryVault::default(),
        removed,
        release: Mutex::new(released),
    });
    let provider =
        LoopbackModelProvider::new("127.0.0.1:8765".parse().unwrap(), "fixture", None).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let probe = mounted_probe(&mut runtime, provider.clone()).await;
    let credentials = Arc::new(ModelCredentials::with_vault(
        SqliteStore::open_in_memory().unwrap(),
        provider,
        Arc::new(tempfile::tempfile().unwrap()),
        vault.clone(),
    ));
    let rotate = |identity: &str, expected_version, secret: &str| {
        let command = http::Command {
            request_id: identity.into(),
            idempotency_key: identity.into(),
            expected_version,
            actor: "launcher:fixture".into(),
        };
        let proof = credentials
            .prepare(&command, Zeroizing::new(secret.into()), probe.clone())
            .unwrap();
        credentials.confirm(&command, &proof).unwrap()
    };
    let old = rotate("first", None, OLD);
    let new = rotate("second", Some(old.clone()), NEW);

    let writes = DetachedWrites::default();
    writes.pause();
    let (stop, stopped) = watch::channel(false);
    let (_shutdown, shutdown) = watch::channel(false);
    let service = runtime
        .mount_service::<_, CredentialJobsService>(CredentialJobsPlugin, (stopped, shutdown))
        .await
        .unwrap();
    let worker = service
        .start_model_cleanup(credentials, writes.clone())
        .unwrap();
    assert!(
        timeout(Duration::from_millis(150), removals.recv())
            .await
            .is_err(),
        "maintenance must prevent starting vault removal"
    );
    assert!(vault.load(&old).unwrap().is_some());

    writes.resume();
    assert_eq!(
        timeout(Duration::from_secs(3), removals.recv())
            .await
            .unwrap(),
        Some(old.clone())
    );
    writes.pause();
    let drained = writes.wait_for_idle();
    tokio::pin!(drained);
    assert!(
        futures_util::poll!(&mut drained).is_pending(),
        "maintenance must drain active vault removals"
    );
    release.send(()).unwrap();
    timeout(Duration::from_secs(3), drained).await.unwrap();
    assert!(vault.load(&old).unwrap().is_none());
    assert!(vault.load(&new).unwrap().is_some());

    stop.send_replace(true);
    timeout(Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap();
    runtime.shutdown().await.unwrap();
}
