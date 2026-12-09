//! 从签名包安装到调用及回收，使用平台原生进程、IPC 和隔离器。

use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelTextGateway, TextOperation, TextToolCall, TextToolOutcome,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::{
    ActivationError, HostCompatibility, InstallationError, PluginInstallationStore, PluginManifest,
    PluginPackagePin, TrustedKeyRing, zip_signing_payload,
};
use core_bootstrap::{
    LocalService, WorkerBinding, WorkerTextGateway, install_local_plugin, revoke_local_plugin,
};
use core_contracts::CallContext;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{Cursor, Write},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[tokio::test]
#[cfg_attr(unix, ignore = "需要平台隔离器和可用的内核隔离环境")]
async fn signed_native_worker_round_trips_and_reaps() {
    // Unix socket 地址长度有限，使用短的系统临时目录覆盖 macOS 的限制。
    #[cfg(unix)]
    let data = tempfile::Builder::new()
        .prefix("ca-")
        .tempdir_in(Path::new("/tmp").canonicalize().unwrap())
        .unwrap();
    #[cfg(windows)]
    let data = tempfile::tempdir().unwrap();
    let (package, trust) = signed_text_worker(data.path());
    let package_path = data.path().join("worker.zip");
    fs::write(&package_path, &package).unwrap();
    install_local_plugin(data.path(), &package_path, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(&package));
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{digest}"))
            .unwrap();
    let profile = Profile::default();
    let service = tokio::time::timeout(
        Duration::from_secs(25),
        LocalService::open_with_runtime(
            data.path(),
            "127.0.0.1:0".parse().unwrap(),
            "fixture-token",
            &profile,
            trust.clone(),
            async |service| service.attach_installed_worker(binding, &profile).await,
            |_| Ok(()),
        ),
    )
    .await
    .expect("签名 Worker 启动超时")
    .expect("签名 Worker 启动失败");

    let gateway = WorkerTextGateway::new(
        service.artifact_gateway(),
        service.verified_worker_text_tool(),
    );
    let mut context = CallContext::new(
        "fixture-request".into(),
        "fixture-trace".into(),
        Instant::now() + Duration::from_secs(3),
        "local-user".into(),
    );
    context.workspace_id = Some("workspace".into());
    context.session_id = Some("session".into());
    context.turn_id = Some("turn".into());
    let call = TextToolCall {
        call_id: "fixture-call".into(),
        operation: TextOperation::Uppercase,
        text: "native worker".into(),
    };
    let output = gateway.invoke(&call, None, context.clone()).await.unwrap();
    assert!(matches!(output, TextToolOutcome::Completed(text) if text == "NATIVE WORKER"));
    // 模拟持有服务实例锁的可信协调器持久化精确撤销。已持有的 Worker 路由也必须检查。
    let store =
        PluginInstallationStore::open(data.path().join("plugins"), HostCompatibility::default())
            .unwrap();
    store
        .revoke_installed(
            "fixture.worker",
            &PluginPackagePin {
                version: "1.0.0".into(),
                package_sha256: digest,
            },
            "incident",
            &trust,
        )
        .unwrap();
    assert!(matches!(
        gateway.invoke(&call, None, context).await,
        Ok(TextToolOutcome::Denied)
    ));

    tokio::time::timeout(Duration::from_secs(8), service.serve_until(async {}))
        .await
        .expect("Worker 停止超时")
        .unwrap();
    assert_eq!(
        fs::read_dir(data.path().join("worker-runtime"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn signed_revoked_worker_is_rejected_before_launch() {
    let data = tempfile::tempdir().unwrap();
    let (package, trust) = signed_text_worker(data.path());
    let archive = data.path().join("worker.zip");
    fs::write(&archive, &package).unwrap();
    let installed = install_local_plugin(data.path(), &archive, &trust).unwrap();
    let pin = PluginPackagePin {
        version: installed.receipt.version,
        package_sha256: installed.receipt.package_sha256,
    };
    revoke_local_plugin(data.path(), "fixture.worker", &pin, "withdrawn", &trust).unwrap();
    let binding = WorkerBinding::parse_text_tool(&format!(
        "uppercase=fixture.worker@{}#{}",
        pin.version, pin.package_sha256
    ))
    .unwrap();
    let profile = Profile::default();
    let runtime = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| Ok(()),
    )
    .await;
    let Err(error) = runtime else {
        panic!("revoked Worker was accepted");
    };
    // 清单装配在创建进程前验证已安装版本，应保留精确的撤销错误。
    assert!(
        matches!(
            error
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<ActivationError>()),
            Some(ActivationError::Installation(InstallationError::Revoked))
        ),
        "{error}"
    );
}

fn signed_text_worker(root: &Path) -> (Vec<u8>, TrustedKeyRing) {
    let source = root.join("fixture.rs");
    let artifact_name = if cfg!(windows) {
        "worker.exe"
    } else {
        "worker"
    };
    let executable = root.join(artifact_name);
    fs::write(&source, include_str!("../fixtures/worker_client.rs.txt")).unwrap();
    let output = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg("--edition=2024")
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let artifact = fs::read(executable).unwrap();
    let digest = hex::encode(Sha256::digest(&artifact));
    let manifest = format!(
        r#"manifest_version: 1
plugin_id: fixture.worker
plugin_version: 1.0.0
publisher_id: fixture
key_id: fixture
runtime_kind: worker
target_platforms: [{}-{}]
host_api_range: ^1
protocol_version: codeagent.v1.worker
capabilities:
  - {{ capability_type: tool, name: uppercase, service_version: 1 }}
config_schema: schema/config.json
state_schema: schema/state.json
replace_policy: allowlisted
state_migration: none
health_policy: {{ window_seconds: 5, error_rate_percent: 5, p95_baseline_multiplier: 2, cooldown_seconds: 10 }}
resources: {{ memory_bytes: 134217728, fuel: 1000, concurrency: 1, deadline_seconds: 1 }}
artifact_sha256: {digest}
"#,
        env::consts::OS,
        env::consts::ARCH,
    );
    let parsed = PluginManifest::from_yaml(&manifest).unwrap();
    let checksums = serde_json::to_vec(&serde_json::json!({artifact_name: digest})).unwrap();
    // 固定公开测试密钥只用于临时夹具信任环，生产入口仍校验完整签名链。
    let key = SigningKey::from_bytes(&[7; 32]);
    let signature = key
        .sign(&zip_signing_payload(&parsed, &checksums).unwrap())
        .to_bytes();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert("fixture", key.verifying_key().to_bytes())
        .unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", checksums.as_slice()),
        ("signature.sig", signature.as_slice()),
        (artifact_name, artifact.as_slice()),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    (zip.finish().unwrap().into_inner(), trust)
}
