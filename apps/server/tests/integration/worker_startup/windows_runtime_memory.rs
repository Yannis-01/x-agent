//! 从签名原生进程到正式 Turn 接纳和模型请求，验证检索范围及选版。

use super::{
    http::http,
    runtime_lifecycle::{LAUNCHER, assert_applied, confirmed_body, manage, snapshot},
    *,
};
use axum::{Json, Router, routing::post};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInstallationStore, PluginPackagePin,
};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_session_management::storage::SqliteStore;
use serde_json::{Value, json};
use std::net::SocketAddr;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    time::timeout,
};

fn install(data: &Path, version: &str) -> (String, TrustedKeyRing) {
    let (zip, trust) = signed_fixture_version(data, version, false, "memory.rank", false, false);
    let archive = data.join(format!("memory-{version}.zip"));
    std::fs::write(&archive, &zip).unwrap();
    install_local_plugin(data, &archive, &trust).unwrap();
    (hex::encode(Sha256::digest(&zip)), trust)
}

fn seed_memory(data: &Path) {
    const NOW: &str = "2026-11-22T00:00:00Z";
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    store
        .create_workspace("foreign", "other-owner", "other-root", "p", NOW)
        .unwrap();
    for (id, subject, workspace, contents) in [
        (
            "a",
            "local-user",
            "workspace-local",
            "query query query first",
        ),
        (
            "b",
            "local-user",
            "workspace-local",
            "query second long tail",
        ),
        (
            "outside",
            "other-owner",
            "foreign",
            "query query query forbidden",
        ),
    ] {
        store
            .insert_memory_document(
                id, subject, workspace, None, "fact", contents, id, "v1", NOW,
            )
            .unwrap();
    }
}

async fn create_session(address: SocketAddr, session: &str) {
    let response = http(
        address,
        "POST",
        "/api/v1/sessions",
        &json!({"session_id": session}).to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 201"), "{response}");
}

async fn assert_retrieval(
    address: SocketAddr,
    session: &str,
    observations: &mut mpsc::UnboundedReceiver<Value>,
    expected: &[&str],
) {
    let response = http(
        address,
        "POST",
        &format!("/api/v1/sessions/{session}/turns"),
        &json!({
            "request_id": session, "idempotency_key": session,
            "input": "query", "client_capabilities": []
        })
        .to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let input = timeout(Duration::from_secs(8), observations.recv())
        .await
        .expect("应接收到正式模型请求")
        .unwrap();
    let retrieval = input["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .find(|content| content.starts_with("Retrieved memory"))
        .expect("模型应收到检索引用");
    let citations: Vec<Value> =
        serde_json::from_str(retrieval.split_once('\n').unwrap().1).unwrap();
    let identifiers: Vec<_> = citations
        .iter()
        .map(|citation| citation["reference_id"].as_str().unwrap())
        .collect();
    assert_eq!(identifiers, expected, "{session}");
    assert!(!retrieval.contains("forbidden"));
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn managed_worker_memory_ranks_filtered_candidates_and_falls_back_on_invalid_reply() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (initial, trust) = install(data, "1.0.0");
    let (replacement, _) = install(data, "2.0.0");
    let (invalid, _) = install(data, "3.0.0");
    let (slow, _) = install(data, "4.0.0");
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    let binding = WorkerBinding::parse_memory(&format!("fixture.worker@1.0.0#{initial}")).unwrap();
    let mut service = LocalService::open_with_installed_plugins(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
    )
    .await
    .unwrap();
    service
        .attach_installed_online_worker(binding, &profile)
        .await
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None).unwrap();
    let (observe, mut observations) = mpsc::unbounded_channel();
    let router = Router::new().route("/v1/chat/completions", post(move |Json(input): Json<Value>| {
        observe.send(input).unwrap();
        async { Json(json!({
            "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3}
        })) }
    }));
    let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    create_session(address, "rank-v1").await;
    seed_memory(data);
    assert_retrieval(address, "rank-v1", &mut observations, &["b", "a"]).await;
    let store =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    let pin = PluginPackagePin {
        version: "1.0.0".into(),
        package_sha256: initial,
    };
    // 发布锁被占用时不能发送检索摘要。此时模型仍应收到宿主原始排序。
    let publishing = store
        .dispatch_publication_permit("fixture.worker", &pin)
        .unwrap();
    create_session(address, "rank-fenced").await;
    assert_retrieval(address, "rank-fenced", &mut observations, &["a", "b"]).await;
    drop(publishing);
    for (version, digest, session, expected) in [
        ("2.0.0", replacement, "rank-v2", &["a"][..]),
        ("3.0.0", invalid, "rank-fallback", &["a", "b"][..]),
        ("4.0.0", slow, "rank-timeout", &["a", "b"][..]),
    ] {
        let revision = snapshot(address).await["revision"].as_u64().unwrap();
        let command = confirmed_body(
            address, LAUNCHER, "upgrade", session, revision, version, &digest,
        )
        .await;
        assert_applied(
            manage(address, LAUNCHER, "upgrade", &command).await,
            revision + 1,
        );
        create_session(address, session).await;
        assert_retrieval(address, session, &mut observations, expected).await;
    }
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    model.abort();
}
