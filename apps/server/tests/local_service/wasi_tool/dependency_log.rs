//! 只对成功装配的签名 WASI 包写本机依赖诊断。

use super::{
    admin_client::{command, confirm, manage, view},
    *,
};
use core_bootstrap::WasiMemoryBinding;
use std::{io, sync::Mutex};

const TOOL: &str = "fixture.dependencies.tool";
const MEMORY: &str = "fixture.dependencies.memory";
const LOG_TEST_CHILD: &str = "CODEAGENT_TEST_WASI_DEPENDENCY_LOG_CHILD";
const OPTIONAL: &str = r#"
optional_services:
  - {name: fixture.private-service, version_range: "^1"}
"#;

#[derive(Clone, Default)]
struct DependencyLog(Arc<Mutex<Vec<u8>>>);

impl Write for DependencyLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl DependencyLog {
    fn entries(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap();
        std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["target"] == "codeagent_wasi_dependencies")
            .map(|entry| entry["fields"].clone())
            .collect()
    }
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test(flavor = "current_thread")]
async fn wasi_dependency_diagnostics_follow_publication_and_are_redacted() {
    // 隔离进程全局订阅器，避免并发用例影响日志捕获或写入当前断言。
    if std::env::var_os(LOG_TEST_CHILD).is_none() {
        let test = format!(
            "{}::wasi_dependency_diagnostics_follow_publication_and_are_redacted",
            module_path!().split_once("::").unwrap().1
        );
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test])
            .env(LOG_TEST_CHILD, "1")
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && output.contains("1 passed"),
            "{output}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let mut pins = Vec::new();
    for (version, program) in [("1.0.0", ""), ("2.0.0", "unreachable"), ("3.0.0", "")] {
        pins.push(install(
            data.path(),
            &trust,
            (TOOL, version),
            ("tool", &["uppercase", "count_characters"], "text"),
            "allowlisted",
            program,
        ));
    }
    install(
        data.path(),
        &trust,
        (MEMORY, "1.0.0"),
        ("memory", &["memory.rank"], r#"{"indices":[0]}"#),
        "fixed",
        "",
    );

    let log = DependencyLog::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let mut profile = Profile::default();
    profile.runtime.memory_retrieval_enabled = true;
    let mut service =
        LocalService::open_with_installed_plugins(data.path(), loopback(), TOKEN, &profile, trust)
            .await
            .unwrap();
    let text = |version| {
        ["uppercase", "count_characters"]
            .map(|op| WasiTextBinding::parse(&format!("{op}={TOOL}@{version}")).unwrap())
    };
    let memory = WasiMemoryBinding::parse(&format!("{MEMORY}@1.0.0")).unwrap();
    // 整批启动失败时，即使其他候选先通过探测，也不能报告成功装配。
    assert!(
        service
            .configure_wasi(&text("2.0.0"), Some(&memory))
            .await
            .is_err()
    );
    assert!(log.entries().is_empty());
    service
        .configure_wasi(&text("1.0.0"), Some(&memory))
        .await
        .unwrap();
    let expected = |role| {
        json!({
            "message": "wasi_optional_dependencies_degraded",
            "role": role,
            "missing_optional_services": 1,
            "unavailable_provider_count": 1,
            "incompatible_version_count": 0,
            "affected_functions": "optional_features_unmapped",
            "recovery_condition": "compatible_host_binding_then_reassemble"
        })
    };
    let initial = vec![expected("memory_ranker"), expected("text_tool")];
    assert_eq!(log.entries(), initial);

    let address = service.local_addr().unwrap();
    let model_listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let provider =
        LoopbackModelProvider::new(model_listener.local_addr().unwrap(), "fixture", None)
            .unwrap()
            .with_text_tools(vec![
                TextOperation::Uppercase,
                TextOperation::CountCharacters,
            ]);
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    assert_eq!(view(address, TOOL).await["revision"], 0);
    let mut rejected = command("bad-candidate", 0, "2.0.0", &pins[1]);
    let (status, preview) = manage(address, TOOL, "upgrade", &rejected).await;
    assert_eq!(status, 202, "{preview}");
    rejected["confirmation_token"] = preview["confirmation_token"].clone();
    let (status, reply) = manage(address, TOOL, "upgrade", &rejected).await;
    assert_eq!(status, 403, "{reply}");
    assert_eq!(log.entries(), initial);

    confirm(
        address,
        TOOL,
        "upgrade",
        "ready-candidate",
        0,
        "3.0.0",
        &pins[2],
    )
    .await;
    assert_eq!(view(address, TOOL).await["active_version"], "3.0.0");
    let mut final_entries = initial;
    final_entries.push(expected("text_tool"));
    assert_eq!(log.entries(), final_entries);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

fn install(
    data: &std::path::Path,
    trust: &TrustedKeyRing,
    (id, version): (&str, &str),
    (role, capabilities, reply): (&str, &[&str], &str),
    policy: &str,
    program: &str,
) -> String {
    let path = data.join(format!("{id}-{version}.zip"));
    std::fs::write(
        &path,
        signed_configured_wasi_fixture(
            id,
            version,
            role,
            capabilities,
            reply,
            policy,
            (program, &[], OPTIONAL),
        ),
    )
    .unwrap();
    install_local_plugin(data, &path, trust)
        .unwrap()
        .receipt
        .package_sha256
}
