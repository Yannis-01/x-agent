//! 执行真实签名排序组件。错误回执进入健康窗口，原检索顺序仍可安全交付。

use super::*;
use crate::wasi_tool::memory::seed_memory;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use core_bootstrap::WasiMemoryBinding;

const PLUGIN: &str = "fixture.memory-circuit";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_wasi_memory_receipt_trips_circuit_and_keeps_trusted_order() {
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
    let path = data.join("memory.zip");
    std::fs::write(
        &path,
        signed_capability_fixture_with_program(
            PLUGIN,
            "1.0.0",
            "memory",
            &["memory.rank"],
            r#"{"indices":[1]}"#,
            "allowlisted",
            // 仅大请求污染响应的第一个 Protobuf 标签。短合成输入保留有效的索引回执。
            (
                "local.get 1 i32.const 1024 i32.gt_u if i32.const 16 i32.const 0 i32.store8 end",
                &[],
            ),
        ),
    )
    .unwrap();
    install_local_plugin(data, &path, &trust).unwrap();
    let profile =
        Profile::from_yaml("fixture", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    let mut service =
        LocalService::open_with_installed_plugins(data, loopback(), TOKEN, &profile, trust)
            .await
            .unwrap();
    let binding = WasiMemoryBinding::parse(&format!("{PLUGIN}@1.0.0")).unwrap();
    service.configure_wasi(&[], Some(&binding)).await.unwrap();

    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "memory-circuit", None).unwrap();
    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel();
    let model_router = Router::new().route("/v1/chat/completions", post(move |Json(input): Json<Value>| {
        let seen = seen.clone();
        async move {
            let retrieval = input["messages"].as_array().unwrap().iter().filter_map(|message| message["content"].as_str())
                .find(|text| text.starts_with("Retrieved memory")).expect("expected trusted retrieval");
            let citations: Vec<Value> = serde_json::from_str(retrieval.split_once('\n').unwrap().1).unwrap();
            seen.send(citations.into_iter().map(|item| item["reference_id"].as_str().unwrap().to_owned()).collect::<Vec<_>>()).unwrap();
            Json(json!({"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}],
                "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}}))
        }
    }));
    let model = tokio::spawn(async move { axum::serve(listener, model_router).await.unwrap() });
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    for (id, input) in [
        ("invalid", format!("query {}", "x".repeat(1500))),
        ("fallback", "query".to_owned()),
    ] {
        let headers = headers();
        let response = request(
            address,
            "POST",
            "/api/v1/sessions",
            &headers,
            &json!({"session_id":id}).to_string(),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 201"), "{response}");
        if id == "invalid" {
            // 首个 Session 同时创建默认工作区，种入记忆后再接纳首个 Turn。
            seed_memory(data);
        }
        let response = request(
            address,
            "POST",
            &format!("/api/v1/sessions/{id}/turns"),
            &headers,
            &json!({"request_id":id,"idempotency_key":id,"input":input}).to_string(),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
        let ids = timeout(Duration::from_secs(8), received.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(
            view(address, PLUGIN).await["wasi_health"]["state"],
            "unavailable"
        );
    }
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    model.abort();
}
