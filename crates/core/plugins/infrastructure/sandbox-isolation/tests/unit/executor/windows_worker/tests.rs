use super::*;
use codeagent_plugin_sandbox_isolation::worker_host::{ResourceLimits, rpc::WorkerRpcConfig};
use tokio::{io::AsyncReadExt, sync::oneshot};

#[test]
fn empty_environment_never_inherits_server_credentials() {
    let environment = build_environment(&[("CODEAGENT_WORKER_PIPE", "fixture")]).unwrap();
    let decoded = String::from_utf16(&environment).unwrap();
    assert_eq!(decoded, "CODEAGENT_WORKER_PIPE=fixture\0\0");
    assert!(build_environment(&[("CODEAGENT_WORKER_PIPE", "a\0b")]).is_err());
}

#[tokio::test]
async fn isolated_process_connects_over_its_private_pipe_and_cleans_its_artifact() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("fixture.rs");
    let worker = root.path().join("fixture.exe");
    let inaccessible = root.path().join("outside-worker.txt");
    std::fs::write(&inaccessible, b"host data").unwrap();
    let control = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(
        &source,
        include_str!("../../../fixtures/executor/windows_worker.rs.txt"),
    )
    .unwrap();
    let built = std::process::Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(&worker)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let config = WorkerRpcConfig {
        launch_nonce: new_nonce().unwrap(),
        plugin_id: "fixture.worker".into(),
        plugin_version: control.local_addr().unwrap().to_string(),
        host_api_range: "^1".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: inaccessible.to_str().unwrap().to_owned(),
        capabilities: Vec::new(),
        limits: ResourceLimits {
            max_concurrency: 1,
            max_fuel: 1000,
            max_deadline_ms: 1000,
        },
    };
    let prepared = PreparedWorker::start(
        root.path(),
        &std::fs::read(&worker).unwrap(),
        &config,
        64 << 20,
        false,
        || Ok(()),
    )
    .unwrap();
    let staging = prepared.lifetime._staging.directory.clone();
    let (_stop, mut receiver) = oneshot::channel();
    let (mut io, lifetime, outbound) = prepared
        .accept(&mut receiver, std::time::Duration::from_secs(4), None)
        .await
        .unwrap()
        .unwrap();
    assert!(outbound.is_none());
    let mut response = [0; 5];
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        io.read_exact(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(&response, b"ready");
    let observer = crate::executor::WorkerProcessObservation::default();
    let observation_lifetime = observer.bind(lifetime.resource_source(), lifetime.artifact_bytes());
    let live = observer.sample();
    assert!(live.cpu_millis.is_some());
    assert!(live.resident_memory_bytes.is_some_and(|bytes| bytes > 0));
    assert_eq!(
        live.disk_used_bytes,
        Some(std::fs::metadata(staging.join("worker.exe")).unwrap().len())
    );
    drop(lifetime);
    drop(observation_lifetime);
    assert!(!staging.exists());
    let exited = observer.sample();
    assert!(exited.cpu_millis >= live.cpu_millis);
    assert_eq!(exited.resident_memory_bytes, None);
    assert_eq!(exited.disk_used_bytes, None);

    // 启动候选还没完成连接就收到停止时，也要回收进程后交付证据。
    let candidate = PreparedWorker::start(
        root.path(),
        &std::fs::read(worker).unwrap(),
        &config,
        64 << 20,
        false,
        || Ok(()),
    )
    .unwrap();
    let staging = candidate.lifetime._staging.directory.clone();
    let (send, mut stop) = oneshot::channel();
    send.send(()).unwrap();
    let (sender, proof) = tokio::sync::watch::channel(None);
    let mut report = TerminationReport::new(sender);
    assert!(
        candidate
            .accept(
                &mut stop,
                std::time::Duration::from_secs(4),
                Some(&mut report)
            )
            .await
            .unwrap()
            .is_none()
    );
    drop(report);
    assert_eq!(*proof.borrow(), Some(Ok(())));
    assert!(!staging.exists());
}
