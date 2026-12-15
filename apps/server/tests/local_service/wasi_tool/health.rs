//! 生产 WASI 工具超限后，HTTP 仅投影同一已验签包记录的事实。

use super::{
    admin_client::{confirm, headers, view},
    *,
};
use axum::extract::State;
use codeagent_plugin_session_management::storage::SqliteStore;

#[path = "health_circuit.rs"]
mod circuit;
#[path = "health_memory_circuit.rs"]
mod memory_circuit;

const MANAGED: &str = "fixture.wasi-budget";
const FIXED: &str = "fixture.wasi-fixed";
const OPTIONAL_SERVICES: &str = r#"
optional_services:
  - {name: fixture.missing, version_range: "^1"}
  - {name: uppercase, version_range: "^1"}
"#;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn runtime_get_observes_the_exact_managed_wasi_budget_and_fixed_binding() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let mut receipts = Vec::new();
    for (plugin, version, role, policy, program) in [
        (
            MANAGED,
            "1.0.0",
            "uppercase",
            "allowlisted",
            // 给合成探测的短请求正常返回，只有真实业务输入才触发超限。
            "local.get 1 i32.const 1024 i32.gt_u if i32.const 1 memory.grow drop end",
        ),
        (MANAGED, "2.0.0", "uppercase", "allowlisted", ""),
        (FIXED, "1.0.0", "count_characters", "fixed", ""),
    ] {
        let path = data.join(format!("{plugin}-{version}.zip"));
        std::fs::write(
            &path,
            signed_configured_wasi_fixture(
                plugin,
                version,
                "tool",
                &[role],
                "healthy response",
                policy,
                (program, &[], OPTIONAL_SERVICES),
            ),
        )
        .unwrap();
        receipts.push(install_local_plugin(data, &path, &trust).unwrap().receipt);
    }
    let mut service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust,
    )
    .await
    .unwrap();
    service
        .configure_wasi(
            &[
                WasiTextBinding::parse(&format!("uppercase={MANAGED}@1.0.0")).unwrap(),
                WasiTextBinding::parse(&format!("count_characters={FIXED}@1.0.0")).unwrap(),
            ],
            None,
        )
        .await
        .unwrap();
    let calls = Arc::new(ModelCalls::default());
    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "wasi-health", None)
        .unwrap()
        .with_text_tools(vec![
            TextOperation::Uppercase,
            TextOperation::CountCharacters,
        ]);
    let router = Router::new()
        .route("/v1/chat/completions", post(model_reply))
        .with_state(calls.clone());
    let model = tokio::spawn(axum::serve(listener, router).into_future());
    let gateway = service.artifact_gateway();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    let selected = view(address, MANAGED).await;
    assert_eq!(
        selected["active_package_sha256"],
        receipts[0].package_sha256
    );
    assert_eq!(
        selected["wasi_health"],
        json!({"managed":true,"state":"ready","exhausted_resource":null})
    );
    assert!(selected.get("worker_health").is_none());
    let fixed = view(address, FIXED).await;
    assert_eq!(fixed["active_package_sha256"], receipts[2].package_sha256);
    assert_eq!(
        fixed["wasi_health"],
        json!({"managed":false,"state":"ready","exhausted_resource":null})
    );
    let passive = get(address, "/api/v1/status", &headers()).await;
    assert!(passive.starts_with("HTTP/1.1 200"), "{passive}");
    calls.assert_counts(0, 0);
    for (index, plugin) in [MANAGED, FIXED].into_iter().enumerate() {
        let degraded = health_check(address, plugin).await;
        assert_eq!(degraded["status"], "degraded", "{degraded}");
        assert_eq!(
            degraded["dependencies"],
            json!({"state":"degraded","bound_services":0,"missing_optional_services":2})
        );
        assert_eq!(degraded["source"], "observation");
        calls.assert_counts(index + 1, 0);
    }

    let authorized = headers();
    assert!(
        request(
            address,
            "POST",
            "/api/v1/sessions",
            &authorized,
            r#"{"session_id":"budget"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    assert!(
        request(
            address,
            "POST",
            "/api/v1/sessions/budget/turns",
            &authorized,
            r#"{"request_id":"budget","idempotency_key":"budget","input":"hit budget"}"#
        )
        .await
        .starts_with("HTTP/1.1 202")
    );
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    timeout(Duration::from_secs(8), async {
        loop {
            if store
                .load_turn("budget-turn-1")
                .unwrap()
                .is_some_and(|turn| turn.state == "Failed")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    calls.assert_counts(2, 1);
    let fault = view(address, MANAGED).await;
    assert_eq!(fault["revision"], selected["revision"]);
    assert_eq!(
        fault["active_package_sha256"],
        selected["active_package_sha256"]
    );
    assert_eq!(
        fault["wasi_health"],
        json!({"managed":true,"state":"unhealthy","exhausted_resource":"memory"})
    );
    assert_eq!(view(address, MANAGED).await, fault);
    assert_eq!(view(address, FIXED).await, fixed);
    calls.assert_counts(2, 1);
    let failed = health_check(address, MANAGED).await;
    assert_eq!(failed["status"], "unavailable", "{failed}");
    assert!(failed.get("dependencies").is_none());
    calls.assert_counts(3, 1);

    let revision = selected["revision"].as_u64().unwrap();
    confirm(
        address,
        MANAGED,
        "upgrade",
        "budget-upgrade",
        revision,
        "2.0.0",
        &receipts[1].package_sha256,
    )
    .await;
    let replacement = view(address, MANAGED).await;
    assert_eq!(
        replacement["active_package_sha256"],
        receipts[1].package_sha256
    );
    assert_eq!(
        replacement["wasi_health"],
        json!({"managed":true,"state":"ready","exhausted_resource":null})
    );
    confirm(
        address,
        MANAGED,
        "disable",
        "budget-disable",
        revision + 1,
        "2.0.0",
        &receipts[1].package_sha256,
    )
    .await;
    let disabled = view(address, MANAGED).await;
    assert!(disabled["active_package_sha256"].is_null());
    assert_eq!(
        disabled["wasi_health"],
        json!({"managed":true,"state":"not_selected","exhausted_resource":null})
    );
    calls.assert_counts(3, 1);
    let disabled_check = health_check(address, MANAGED).await;
    assert_eq!(disabled_check["status"], "not_selected", "{disabled_check}");
    assert!(disabled_check.get("dependencies").is_none());
    calls.assert_counts(4, 1);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    model.abort();
}

async fn health_check(address: SocketAddr, plugin_id: &str) -> Value {
    let response = request(
        address,
        "POST",
        "/api/v1/status/health-check",
        &headers(),
        "{}",
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let report: Value = serde_json::from_str(body).unwrap();
    assert_eq!(report["model_dependency"], "healthy");
    report["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["plugin_id"] == plugin_id)
        .unwrap_or_else(|| panic!("{report}"))
        .clone()
}

#[derive(Default)]
struct ModelCalls {
    probes: AtomicUsize,
    business: AtomicUsize,
}

impl ModelCalls {
    fn assert_counts(&self, probes: usize, business: usize) {
        assert_eq!(
            self.probes.load(Ordering::Acquire),
            probes,
            "模型健康探测次数"
        );
        assert_eq!(
            self.business.load(Ordering::Acquire),
            business,
            "模型业务调用次数"
        );
    }
}

async fn model_reply(
    State(calls): State<Arc<ModelCalls>>,
    Json(input): Json<Value>,
) -> Json<Value> {
    let choice = if input.get("tools").is_none() {
        assert_eq!(input["max_tokens"], 1, "{input}");
        assert_eq!(input["messages"], json!([{"role":"user","content":"OK"}]));
        assert!(input.get("tool_choice").is_none(), "{input}");
        calls.probes.fetch_add(1, Ordering::AcqRel);
        json!({
            "index":0,"finish_reason":"stop","message":{"role":"assistant","content":"OK"}
        })
    } else {
        assert_eq!(
            input["messages"].as_array().unwrap().last().unwrap()["content"],
            "hit budget"
        );
        assert!(
            input["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "uppercase")
        );
        calls.business.fetch_add(1, Ordering::AcqRel);
        let arguments = json!({"text": "x".repeat(2048)}).to_string();
        json!({
            "index":0,"finish_reason":"tool_calls",
            "message":{"role":"assistant","content":null,"tool_calls":[{
                "id":"budget-test","type":"function","function":{"name":"uppercase","arguments":arguments}
            }]}
        })
    };
    Json(json!({
        "choices":[choice],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}
    }))
}
