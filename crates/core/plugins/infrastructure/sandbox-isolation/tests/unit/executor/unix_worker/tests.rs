//! Unix Worker 的暂存隔离和最小环境约束。

use super::*;

#[test]
fn staging_requires_a_canonical_private_directory() {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir().unwrap();
    let private = fixture.path().canonicalize().unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(private_root(&private).unwrap(), private);

    let alias = private.join("alias");
    symlink(&private, &alias).unwrap();
    assert_eq!(
        private_root(&alias).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );

    fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        private_root(&private).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn staging_rejects_private_root_under_a_replaceable_ancestor() {
    let outer = tempfile::tempdir().unwrap();
    let inner = tempfile::Builder::new().tempdir_in(outer.path()).unwrap();
    let root = inner.path().canonicalize().unwrap();
    fs::set_permissions(outer.path(), fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        private_root(&root).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn artifact_publish_is_create_new_and_rejects_existing_entries() {
    let fixture = tempfile::tempdir().unwrap();
    let (staged, length) = write_worker(fixture.path(), b"verified bytes").unwrap();
    assert_eq!(length, Some(14));
    assert_eq!(staged.metadata().unwrap().mode() & 0o777, 0o500);
    assert_eq!(fs::read(&staged).unwrap(), b"verified bytes");
    assert_eq!(
        write_worker(fixture.path(), b"replacement")
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists,
    );
    assert_eq!(fs::read(staged).unwrap(), b"verified bytes");
}

#[test]
fn sandbox_binaries_do_not_fall_back_to_a_user_executable() {
    let missing = tempfile::tempdir().unwrap().path().join("missing-sandbox");
    assert_eq!(
        trusted_program(&missing).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
}

#[tokio::test]
async fn native_worker_cannot_read_host_data_open_tcp_or_create_a_process() {
    use std::process::Command as BuildCommand;
    use tokio::io::AsyncReadExt;

    // 发行环境必须安装对应隔离器；平台 CI 可启用本测试验证真实内核边界。
    if std::env::var_os("CODEAGENT_TEST_NATIVE_WORKER").is_none() {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let sentinel = root.join("private.txt");
    fs::write(&sentinel, b"outside worker grants").unwrap();
    let source = root.join("fixture.rs");
    let binary = root.join("fixture");
    fs::write(
        &source,
        include_str!("../../../fixtures/executor/unix_worker.rs.txt"),
    )
    .unwrap();
    let built = BuildCommand::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["--edition", "2024"])
        .arg(source)
        .arg("-o")
        .arg(&binary)
        .env("CODEAGENT_TEST_SENTINEL", &sentinel)
        .status()
        .unwrap();
    assert!(built.success());
    let identity = WorkerRpcConfig {
        launch_nonce: new_nonce().unwrap(),
        plugin_id: "sandbox.test".into(),
        plugin_version: "1.0.0".into(),
        host_api_range: ">=1.0.0".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: "fixture".into(),
        capabilities: Default::default(),
        limits: codeagent_plugin_sandbox_isolation::worker_host::ResourceLimits {
            max_concurrency: 1,
            max_fuel: 100,
            max_deadline_ms: 1000,
        },
    };
    let worker = PreparedWorker::start(
        &root,
        &fs::read(&binary).unwrap(),
        &identity,
        256 << 20,
        false,
        || Ok(()),
    )
    .expect("native isolation could not start");
    let (_stop, mut signal) = oneshot::channel();
    let (mut io, mut process, outbound) = worker
        .accept(&mut signal, Duration::from_secs(5), None)
        .await
        .expect("isolated Worker did not connect")
        .unwrap();
    assert!(outbound.is_none());
    let mut checks = [0; 5];
    tokio::time::timeout(Duration::from_secs(5), io.read_exact(&mut checks))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        checks, [1; 5],
        "the sandbox did not enforce an isolation boundary"
    );
    let observer = crate::executor::WorkerProcessObservation::default();
    let observation_lifetime = observer.bind(process.resource_source(), process.artifact_bytes());
    let live = observer.sample();
    assert!(live.cpu_millis.is_some());
    assert!(live.resident_memory_bytes.is_some_and(|bytes| bytes > 0));
    assert_eq!(
        live.disk_used_bytes,
        Some(fs::metadata(binary).unwrap().len())
    );
    drop(io);
    tokio::time::timeout(Duration::from_secs(5), process.wait())
        .await
        .unwrap()
        .unwrap();
    drop(process);
    drop(observation_lifetime);
    assert_eq!(observer.sample().resident_memory_bytes, None);
    assert_eq!(observer.sample().disk_used_bytes, None);
}
