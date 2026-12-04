use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelTextGateway, TextOperation, TextToolCall, TextToolOutcome,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_extension_management::{PluginManifest, TrustedKeyRing, zip_signing_payload};
use core_bootstrap::{
    LocalService, ReasonCode, StatusFile, WorkerBinding, WorkerTextGateway, install_local_plugin,
};
use core_contracts::{CallContext, ErrorCategory};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::{
    env,
    io::{Cursor, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[path = "windows_external_effect.rs"]
mod external_effect;
#[path = "windows_http.rs"]
mod http;
#[path = "windows_model_provider.rs"]
mod model_provider;
#[path = "windows_runtime_health.rs"]
mod runtime_health;
#[path = "windows_runtime_lifecycle.rs"]
mod runtime_lifecycle;
#[path = "windows_runtime_memory.rs"]
mod runtime_memory;
#[path = "windows_runtime_migration.rs"]
mod runtime_migration;
#[path = "windows_runtime_tool.rs"]
mod runtime_tool;

#[tokio::test]
async fn verified_worker_starts_and_is_reaped_through_the_server() {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) = signed_fixture(data.path(), false, "fixture_reader");
    let package = data.path().join("fixture.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();

    let profile = Profile::default();
    let bind = "127.0.0.1:0".parse().unwrap();
    let wrong_digest =
        WorkerBinding::parse(&format!("fixture.worker@1.0.0#{}", "0".repeat(64))).unwrap();
    let rejected = LocalService::open_with_runtime(
        data.path(),
        bind,
        "fixture-token",
        &profile,
        trust.clone(),
        async |service| {
            service
                .attach_installed_worker(wrong_digest, &profile)
                .await
        },
        |_| panic!("运行时验签失败后不能发布凭据"),
    )
    .await;
    assert!(rejected.is_err());
    assert_eq!(
        StatusFile::new(data.path())
            .read()
            .unwrap()
            .unwrap()
            .reason_code,
        ReasonCode::RuntimeUnavailable
    );
    assert!(!data.path().join("worker-runtime").exists());

    let digest = hex::encode(Sha256::digest(&zip));
    let binding = WorkerBinding::parse(&format!("fixture.worker@1.0.0#{digest}")).unwrap();
    let service = tokio::time::timeout(
        Duration::from_secs(25),
        LocalService::open_with_runtime(
            data.path(),
            bind,
            "fixture-token",
            &profile,
            trust,
            async |service| service.attach_installed_worker(binding, &profile).await,
            |_| Ok(()),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(8), service.serve_until(async {}))
        .await
        .expect("Worker 清理应早于服务停机完成")
        .unwrap();
    assert_eq!(
        std::fs::read_dir(data.path().join("worker-runtime"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_exit_during_credential_preparation_blocks_service_readiness() {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) = signed_fixture(data.path(), true, "fixture_reader");
    let package = data.path().join("fixture.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(&zip));
    let binding = WorkerBinding::parse(&format!("fixture.worker@1.0.0#{digest}")).unwrap();
    let profile = Profile::default();
    let prepared = AtomicBool::new(false);
    let startup = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| {
            prepared.store(true, Ordering::SeqCst);
            let staging = data.path().join("worker-runtime");
            let deadline = Instant::now() + Duration::from_secs(5);
            // 等监督器清理真实子进程，确保退出发生在凭据回调返回前。
            while std::fs::read_dir(&staging).unwrap().next().is_some() {
                assert!(Instant::now() < deadline, "Worker 未及时退出");
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(())
        },
    )
    .await;
    assert!(prepared.load(Ordering::SeqCst));
    assert!(startup.is_err());
    let status = StatusFile::new(data.path()).read().unwrap().unwrap();
    assert_eq!(status.reason_code, ReasonCode::RuntimeUnavailable);
    assert!(status.last_successful_start.is_none());
}

#[tokio::test]
async fn signed_worker_text_route_checks_results_and_sends_cancellation() {
    exercise_signed_worker_text_route(false).await;
}

#[tokio::test]
async fn signed_worker_stream_route_checks_results_and_sends_cancellation() {
    exercise_signed_worker_text_route(true).await;
}

async fn exercise_signed_worker_text_route(streaming: bool) {
    let data = tempfile::tempdir().unwrap();
    let (zip, trust) = signed_fixture_with_mode(data.path(), false, "uppercase", streaming);
    let package = data.path().join("fixture.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data.path(), &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(&zip));
    let selection = format!("uppercase=fixture.worker@1.0.0#{digest}");
    let binding = if streaming {
        WorkerBinding::parse_stream_text_tool(&selection)
    } else {
        WorkerBinding::parse_text_tool(&selection)
    }
    .unwrap();
    // 传输测试故意先注入坏回执，再检查同一连接的取消与断线。熔断另有真实进程用例。
    let profile = Profile::from_yaml(
        "transport-only",
        "runtime:\n  plugin_health:\n    error_rate_percent: 100\n    p95_baseline_multiplier: 255\n",
    )
    .unwrap();
    let service = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let native_tool = service
        .verified_worker_text_tool()
        .expect("signed native tool");
    let gateway = WorkerTextGateway::new(service.artifact_gateway(), Some(native_tool));
    let context = || {
        let mut context = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(3),
            "local-user".into(),
        );
        context.workspace_id = Some("workspace".into());
        context.session_id = Some("session".into());
        context.turn_id = Some("turn".into());
        context
    };
    let call = |text: &str| TextToolCall {
        call_id: text.into(),
        operation: TextOperation::Uppercase,
        text: text.into(),
    };
    assert!(
        matches!(gateway.invoke(&call("native worker"), None, context()).await.unwrap(),
        TextToolOutcome::Completed(text) if text == "NATIVE WORKER")
    );
    if !streaming {
        assert!(matches!(
            gateway.invoke(&call("bad-response"), None, context()).await,
            Err(ErrorCategory::Unavailable)
        ));
    }
    let held = context();
    let token = held.cancellation_token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        token.cancel();
    });
    let held_result = gateway.invoke(&call("hold"), None, held).await;
    assert!(
        matches!(held_result, Err(ErrorCategory::Cancelled)),
        "{held_result:?}"
    );
    assert!(
        matches!(gateway.invoke(&call("after cancel"), None, context()).await.unwrap(),
        TextToolOutcome::Completed(text) if text == "AFTER CANCEL")
    );
    let invalid_invocation = if streaming {
        "bad-response"
    } else {
        "disconnect invocation"
    };
    assert!(matches!(
        gateway
            .invoke(&call(invalid_invocation), None, context())
            .await,
        Err(ErrorCategory::Unavailable)
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        let staging = data.path().join("worker-runtime");
        while std::fs::read_dir(&staging).unwrap().next().is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("独立调用连接失效后应清理进程");
    service.serve_until(async {}).await.unwrap();
    assert!(matches!(
        gateway.invoke(&call("closed"), None, context()).await,
        Err(ErrorCategory::Unavailable)
    ));
}

fn signed_fixture(
    root: &Path,
    exit_after_probe: bool,
    capability: &str,
) -> (Vec<u8>, TrustedKeyRing) {
    signed_fixture_with_mode(root, exit_after_probe, capability, false)
}

fn signed_fixture_with_mode(
    root: &Path,
    exit_after_probe: bool,
    capability: &str,
    streaming: bool,
) -> (Vec<u8>, TrustedKeyRing) {
    signed_fixture_version(
        root,
        "1.0.0",
        exit_after_probe,
        capability,
        streaming,
        false,
    )
}

fn signed_fixture_version(
    root: &Path,
    version: &str,
    exit_after_probe: bool,
    capability: &str,
    streaming: bool,
    omit_health: bool,
) -> (Vec<u8>, TrustedKeyRing) {
    signed_fixture_version_with_policy(
        root,
        version,
        exit_after_probe,
        capability,
        streaming,
        omit_health,
        "allowlisted",
    )
}

fn signed_fixture_version_with_policy(
    root: &Path,
    version: &str,
    exit_after_probe: bool,
    capability: &str,
    streaming: bool,
    omit_health: bool,
    replace_policy: &str,
) -> (Vec<u8>, TrustedKeyRing) {
    signed_worker_archive(
        root,
        version,
        capability,
        WorkerFixtureOptions {
            exit_after_probe,
            streaming,
            omit_health,
            replace_policy,
            state_schema: None,
        },
    )
}

struct WorkerFixtureOptions<'a> {
    exit_after_probe: bool,
    streaming: bool,
    omit_health: bool,
    replace_policy: &'a str,
    state_schema: Option<&'a [u8]>,
}

fn signed_worker_archive(
    root: &Path,
    version: &str,
    capability: &str,
    options: WorkerFixtureOptions<'_>,
) -> (Vec<u8>, TrustedKeyRing) {
    signed_worker_archive_with_services(root, version, capability, options, "")
}

fn signed_worker_archive_with_services(
    root: &Path,
    version: &str,
    capability: &str,
    options: WorkerFixtureOptions<'_>,
    services: &str,
) -> (Vec<u8>, TrustedKeyRing) {
    signed_worker_archive_with_limits(root, version, capability, options, services, 1)
}

fn signed_worker_archive_with_limits(
    root: &Path,
    version: &str,
    capability: &str,
    options: WorkerFixtureOptions<'_>,
    services: &str,
    deadline_seconds: u64,
) -> (Vec<u8>, TrustedKeyRing) {
    let WorkerFixtureOptions {
        exit_after_probe,
        streaming,
        omit_health,
        replace_policy,
        state_schema,
    } = options;
    let source = root.join("fixture.rs");
    let worker = root.join("fixture.exe");
    std::fs::write(&source, include_str!("../fixtures/worker_client.rs.txt")).unwrap();
    let mut compiler = std::process::Command::new("rustc");
    if exit_after_probe {
        compiler.args(["--cfg", "exit_after_probe"]);
    }
    if streaming {
        compiler.args(["--cfg", "text_stream"]);
    }
    if omit_health {
        compiler.args(["--cfg", "omit_health"]);
    }
    if state_schema.is_some() {
        compiler.args(["--cfg", "stateful_migration"]);
        if capability == "uppercase" {
            compiler.args(["--cfg", "stateful_text"]);
        }
    }
    let migration = if state_schema.is_some() {
        "required"
    } else {
        "none"
    };
    let capability_type = match capability {
        "offline_model" => {
            compiler.args(["--cfg", "model_provider"]);
            "provider"
        }
        "memory.rank" => {
            compiler.args(["--cfg", "memory_ranker"]);
            "memory"
        }
        "executor.save_note" => {
            compiler.args(["--cfg", "note_executor"]);
            "executor"
        }
        _ => "tool",
    };
    let built = compiler
        .arg("--edition=2024")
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
    let payload = std::fs::read(worker).unwrap();
    let digest = hex::encode(Sha256::digest(&payload));
    let manifest = format!(
        r#"manifest_version: 1
plugin_id: fixture.worker
plugin_version: {version}
publisher_id: fixture
key_id: fixture
runtime_kind: worker
target_platforms: [windows-{}]
host_api_range: ^1
protocol_version: codeagent.v1.worker
capabilities:
  - {{ capability_type: {capability_type}, name: {capability}, service_version: 1 }}
{services}config_schema: schema/config.json
state_schema: schema/state.json
replace_policy: {replace_policy}
state_migration: {migration}
health_policy: {{ window_seconds: 5, error_rate_percent: 5, p95_baseline_multiplier: 2, cooldown_seconds: 10 }}
resources: {{ memory_bytes: 134217728, fuel: 1000, concurrency: 1, deadline_seconds: {deadline_seconds} }}
artifact_sha256: {digest}
"#,
        env::consts::ARCH
    );
    let parsed = PluginManifest::from_yaml(&manifest).unwrap();
    let mut checksums = serde_json::json!({"worker.exe": digest});
    if let Some(schema) = state_schema {
        checksums["schema/state.json"] = hex::encode(Sha256::digest(schema)).into();
    }
    let checksums = checksums.to_string();
    let key = SigningKey::from_bytes(&[7; 32]);
    let signature = key
        .sign(&zip_signing_payload(&parsed, checksums.as_bytes()).unwrap())
        .to_bytes();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert("fixture", key.verifying_key().to_bytes())
        .unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut entries = vec![
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", checksums.as_bytes()),
        ("signature.sig", signature.as_slice()),
        ("worker.exe", payload.as_slice()),
    ];
    if let Some(schema) = state_schema {
        entries.push(("schema/state.json", schema));
    }
    for (path, body) in entries {
        zip.start_file(path, SimpleFileOptions::default()).unwrap();
        zip.write_all(body).unwrap();
    }
    (zip.finish().unwrap().into_inner(), trust)
}
