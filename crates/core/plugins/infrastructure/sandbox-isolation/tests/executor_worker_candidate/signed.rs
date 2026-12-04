//! 签名包工件只用来绑定身份，测试通过进程内 RPC 运行受信任的只读适配器。

use codeagent_plugin_extension_management::PluginManifestExt as _;
use super::*;
use codeagent_plugin_extension_management::{
    TrustedKeyRing, VerifiedPluginPackage, verify_zip_package, zip_signing_payload,
};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

fn package(artifact: &[u8]) -> VerifiedPluginPackage {
    arranged_package(artifact, false)
}

fn arranged_package(artifact: &[u8], reverse: bool) -> VerifiedPluginPackage {
    sign_worker(fixture_manifest(PLUGIN, NEW), "worker", artifact, reverse)
}

fn sign_worker(
    manifest: PluginManifest,
    artifact_name: &str,
    artifact: &[u8],
    reverse: bool,
) -> VerifiedPluginPackage {
    let (archive, trust) = signed_worker_bundle(manifest, artifact_name, artifact, reverse);
    verify_zip_package(&archive, &trust).unwrap()
}

fn signed_worker_bundle(
    mut manifest: PluginManifest,
    artifact_name: &str,
    artifact: &[u8],
    reverse: bool,
) -> (Vec<u8>, TrustedKeyRing) {
    let digest = hex::encode(Sha256::digest(artifact));
    manifest.artifact_sha256 = digest.clone();
    let manifest_yaml = manifest.canonical_bytes().unwrap();
    let checksums = format!("{{\"{artifact_name}\":\"{digest}\"}}");
    let key = SigningKey::from_bytes(&[7; 32]);
    let signature = key
        .sign(&zip_signing_payload(&manifest, checksums.as_bytes()).unwrap())
        .to_bytes();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert("fixture", key.verifying_key().to_bytes())
        .unwrap();
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    let mut members = [
        ("manifest.yaml", manifest_yaml.as_slice()),
        ("checksums.json", checksums.as_bytes()),
        ("signature.sig", signature.as_slice()),
        (artifact_name, artifact),
    ];
    if reverse {
        members.reverse();
    }
    for (name, content) in members {
        archive
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(content).unwrap();
    }
    (archive.finish().unwrap().into_inner(), trust)
}

#[cfg(windows)]
#[tokio::test]
async fn revoked_verified_worker_never_enters_windows_process_creation() {
    use codeagent_plugin_configuration_and_feature_flags::PublishedProfile;
    use codeagent_plugin_extension_management::{
        HostCompatibility, InstallationError, PluginInstallationStore, PluginPackagePin,
    };
    use codeagent_plugin_sandbox_isolation::executor::{
        RunningWorker, WorkerProcessError, WorkerStateStartup,
    };
    use std::{io::ErrorKind, sync::mpsc};

    let mut manifest = fixture_manifest(PLUGIN, NEW);
    manifest.resources.memory_bytes = 128 * 1024 * 1024;
    // 此签名夹具可暂存。若越过撤销判断进入 CreateProcessW，将得到坏映像错误。
    let (archive, trust) =
        signed_worker_bundle(manifest, "worker.exe", b"invalid Win32 worker image", false);
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("plugins")).unwrap();
    let store = PluginInstallationStore::open(
        directory.path().join("plugins"),
        HostCompatibility::default(),
    )
    .unwrap();
    store.install_signed_package(&archive, &trust).unwrap();
    let pin = PluginPackagePin {
        version: NEW.into(),
        package_sha256: hex::encode(Sha256::digest(&archive)),
    };
    let verified = store.load_pinned(PLUGIN, &pin, &trust).unwrap();
    let staging = directory.path().join("staging");
    std::fs::create_dir(&staging).unwrap();
    let (reached, staged) = mpsc::channel();
    let (published, revoked) = mpsc::channel();
    let error = std::thread::scope(|scope| {
        let ledger = &store;
        let package = &pin;
        let trusted = &trust;
        scope.spawn(move || {
            staged.recv_timeout(Duration::from_secs(5)).unwrap();
            let (_, first_publish) = ledger
                .revoke_installed_emergency(PLUGIN, package, "fixture launch race", trusted)
                .unwrap();
            assert!(first_publish);
            published.send(()).unwrap();
        });
        RunningWorker::launch_verified_with_live_profile_guarded(
            &codeagent_plugin_sandbox_isolation::worker_host::standalone_worker_host(),
            &mut PluginRouter::default(),
            &verified,
            &staging,
            ReadOnlyFixture,
            |_| {},
            PublishedProfile::new(ConfigManager::new().current()),
            None,
            async { Ok(()) },
            (),
            None,
            WorkerStateStartup::Legacy,
            || {
                // 暂存及沙箱准备已经完成。独立线程先写入真实 P0，再尝试最终许可。
                assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 1);
                reached.send(()).unwrap();
                revoked.recv_timeout(Duration::from_secs(5)).unwrap();
                store
                    .dispatch_publication_permit(PLUGIN, &pin)
                    .map_err(|error| {
                        assert!(matches!(error, InstallationError::Revoked));
                        std::io::Error::new(ErrorKind::PermissionDenied, error)
                    })
            },
        )
        .err()
        .expect("不得启动已撤销工件")
    });
    assert!(
        matches!(error, WorkerProcessError::Process(ref error) if error.kind() == ErrorKind::PermissionDenied),
        "{error:?}"
    );
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn worker_memory_mode_rejects_a_different_signed_memory_capability_before_staging() {
    use codeagent_plugin_sandbox_isolation::executor::{
        RunningWorker, WorkerInvocationMode, WorkerProcessError,
    };

    // 夹具的签名能力类型为 memory，名称刻意不是 memory.rank。
    let artifact_name = if cfg!(windows) {
        "worker.exe"
    } else {
        "worker"
    };
    let package = sign_worker(
        fixture_manifest(PLUGIN, NEW),
        artifact_name,
        b"must not be staged",
        false,
    );
    let directory = tempfile::tempdir().unwrap();
    let staging = directory.path().join("not-a-staging-directory");
    std::fs::write(&staging, b"staging sentinel").unwrap();
    let error = RunningWorker::launch_verified(
        &codeagent_plugin_sandbox_isolation::worker_host::standalone_worker_host(),
        &mut PluginRouter::default(),
        &package,
        &staging,
        ReadOnlyFixture,
        |_| {},
        &ConfigManager::new().current(),
        None,
        async { Ok(()) },
        (),
        Some(WorkerInvocationMode::MemoryRanker),
    )
    .err()
    .expect("不同签名能力不能激活记忆排序");
    assert!(
        matches!(error, WorkerProcessError::UnsupportedPermissions),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&staging).unwrap(), b"staging sentinel");
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn missing_required_service_is_rejected_before_isolated_process_preparation() {
    use codeagent_plugin_extension_management::{DependencyError, ServiceRequirement};
    use codeagent_plugin_sandbox_isolation::executor::{RunningWorker, WorkerProcessError};

    let mut manifest = fixture_manifest(PLUGIN, NEW);
    manifest.required_services.push(ServiceRequirement {
        name: "fixture.required".into(),
        version_range: "^1".into(),
    });
    let artifact_name = if cfg!(windows) {
        "worker.exe"
    } else {
        "worker"
    };
    let package = sign_worker(manifest, artifact_name, b"unexecuted worker fixture", false);
    let directory = tempfile::tempdir().unwrap();
    // 使用普通文件作为预备目录。若进入操作系统准备，会先报路径错误。
    let staging = directory.path().join("not-a-staging-directory");
    std::fs::write(&staging, b"staging sentinel").unwrap();
    let profile = ConfigManager::new().current();
    let launch = |router: &mut PluginRouter| {
        RunningWorker::launch_verified(
            &codeagent_plugin_sandbox_isolation::worker_host::standalone_worker_host(),
            router,
            &package,
            &staging,
            ReadOnlyFixture,
            |_| {},
            &profile,
            None,
            async { Ok(()) },
            (),
            None,
        )
        .err()
        .expect("夹具不应启动子进程")
    };
    let mut router = PluginRouter::default();
    let blocked = launch(&mut router);
    assert!(
        matches!(
            blocked,
            WorkerProcessError::Candidate(WorkerCandidateError::Route(RouteError::Dependencies(
                DependencyError::MissingRequired { ref name, .. }
            ))) if name == "fixture.required"
        ),
        "{blocked:?}"
    );
    assert_eq!(
        router.load_entry(PLUGIN, NEW),
        Err(RouteError::InvalidState)
    );
    assert_eq!(std::fs::read(&staging).unwrap(), b"staging sentinel");

    router
        .register_builtin_service("fixture.required", "1.0.0")
        .unwrap();
    let attempted = launch(&mut router);
    assert!(
        matches!(attempted, WorkerProcessError::Process(_)),
        "{attempted:?}"
    );
    assert_eq!(
        router.load_entry(PLUGIN, NEW),
        Err(RouteError::InvalidState)
    );
}

fn config(package: &VerifiedPluginPackage) -> WorkerRpcConfig {
    let mut config = worker_config(PLUGIN, NEW);
    config.capability_digest = package
        .plugin()
        .manifest
        .worker_capability_digest()
        .unwrap();
    config
}

#[tokio::test]
async fn verified_worker_admission_binds_the_host_and_the_exact_package_version() {
    let first = package(b"unexecuted fixture");
    let different = package(b"another unexecuted fixture");
    let repacked = arranged_package(b"unexecuted fixture", true);
    assert_eq!(first.plugin(), repacked.plugin());
    assert_ne!(first.package_sha256(), repacked.package_sha256());
    let mut router = PluginRouter::default();
    let mut host = host_from_config(config(&different), async { Ok(()) });
    assert!(matches!(
        WorkerCandidate::start_verified_package(&mut router, &first, &mut host),
        Err(WorkerCandidateError::ManifestMismatch("capability_digest"))
    ));
    assert_eq!(router.manifest(PLUGIN, NEW), Err(RouteError::NotFound));

    let mut host = host_from_config(config(&first), async { Ok(()) });
    let candidate =
        WorkerCandidate::start_verified_package(&mut router, &first, &mut host).unwrap();
    let mut replacement = host_from_config(config(&different), async { Ok(()) });
    assert!(matches!(
        WorkerCandidate::start_verified_package(&mut router, &different, &mut replacement),
        Err(WorkerCandidateError::Route(RouteError::Duplicate))
    ));
    let mut replacement = host_from_config(config(&repacked), async { Ok(()) });
    assert!(matches!(
        WorkerCandidate::start_verified_package(&mut router, &repacked, &mut replacement),
        Err(WorkerCandidateError::Route(RouteError::Duplicate))
    ));
    let (peer, io) = duplex(16 * 1024);
    let server = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), pending()));
    let mut client = connect(peer).await;
    let config = config(&first);
    client
        .handshake(HandshakeRequest {
            plugin_id: config.plugin_id,
            plugin_version: config.plugin_version,
            host_api_range: config.host_api_range,
            protocol_version: config.protocol_version,
            capability_digest: config.capability_digest,
            launch_nonce: config.launch_nonce,
            runtime_kind: "worker".into(),
            request_id: Some("signed-handshake".into()),
        })
        .await
        .unwrap();
    assert_eq!(
        timeout(TIMEOUT, candidate.wait_for_startup())
            .await
            .unwrap(),
        WorkerReadiness::Ready
    );
    candidate.promote(&mut router).unwrap();
    assert_eq!(router.routed_version(PLUGIN), Ok(NEW));
    drop(client);
    timeout(TIMEOUT, server).await.unwrap().unwrap().unwrap();
}
