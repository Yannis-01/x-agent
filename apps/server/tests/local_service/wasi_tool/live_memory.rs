//! 通过真实模型请求观察签名 Wasi Memory 的在线切流、拒绝和恢复。

use super::{
    admin_client::{command, confirm, headers, manage, view},
    memory::seed_memory,
    *,
};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use core_bootstrap::WasiMemoryBinding;
use rusqlite::Connection;
use std::{io, path::Path};
use tokio::{sync::Mutex, task::JoinHandle};

const MEMORY: &str = "fixture.memory-live";
const COMPANION: &str = "fixture.tool-live";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn online_memory_rejects_fixed_candidate_and_restores_exact_ranking_after_restart() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path();
    let mut trust = TrustedKeyRing::default();
    let signer = SigningKey::from_bytes(&[0x23; 32]);
    trust
        .insert("fixture", signer.verifying_key().to_bytes())
        .unwrap();

    let original = install_ranker(data, &trust, "1.0.0", r#"{"indices":[0]}"#, "allowlisted");
    let replacement = install_ranker(data, &trust, "2.0.0", r#"{"indices":[1]}"#, "allowlisted");
    let fixed = install_ranker(data, &trust, "3.0.0", r#"{"indices":[]}"#, "fixed");
    install_package(
        data,
        &trust,
        COMPANION,
        "1.0.0",
        signed_capability_fixture_with_policy(
            COMPANION,
            "1.0.0",
            "tool",
            &["uppercase"],
            "companion tool",
            "allowlisted",
        ),
    );

    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let model_address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (entered, entered_model) = oneshot::channel();
    let (continue_turn, finish_model) = oneshot::channel();
    let model = observe_rankings(listener, Arc::clone(&calls), entered, finish_model);
    let service = start(data, trust.clone(), model_address).await;
    create_session(service.address, "old-memory").await;
    seed_memory(data);

    let first = view(service.address, MEMORY).await;
    let revision = first["revision"].as_u64().unwrap();
    assert_pin(&first, "1.0.0", &original);
    let companion = view(service.address, COMPANION).await;

    // 已签名但禁止替换的包不能创建切流意图，也不能推进路由修订。
    let reject = command("reject-fixed", revision, "3.0.0", &fixed);
    let (code, _) = manage(service.address, MEMORY, "upgrade", &reject).await;
    assert_eq!(code, 403);
    assert_eq!(view(service.address, MEMORY).await, first);
    assert_eq!(view(service.address, COMPANION).await, companion);

    submit_turn(service.address, "old-memory").await;
    timeout(Duration::from_secs(8), entered_model)
        .await
        .unwrap()
        .unwrap();
    let before_cutover = pinned_config(data, "old-memory");
    confirm(
        service.address,
        MEMORY,
        "upgrade",
        "upgrade-memory",
        revision,
        "2.0.0",
        &replacement,
    )
    .await;
    assert_pin(&view(service.address, MEMORY).await, "2.0.0", &replacement);
    assert_eq!(view(service.address, COMPANION).await, companion);
    continue_turn.send(()).unwrap();
    wait_completed(service.address, "old-memory").await;
    assert_eq!(pinned_config(data, "old-memory"), before_cutover);
    submit_and_wait(service.address, "new-memory").await;
    let after_cutover = pinned_config(data, "new-memory");
    assert_ne!(before_cutover, after_cutover);
    service.stop().await;

    let service = start(data, trust.clone(), model_address).await;
    let recovered = view(service.address, MEMORY).await;
    assert_eq!(recovered["revision"], revision + 1);
    assert_pin(&recovered, "2.0.0", &replacement);
    assert_eq!(recovered["previous_version"], "1.0.0");
    assert_eq!(recovered["previous_package_sha256"], original);
    submit_and_wait(service.address, "restarted-memory").await;
    assert_eq!(pinned_config(data, "restarted-memory"), after_cutover);

    confirm(
        service.address,
        MEMORY,
        "rollback",
        "rollback-memory",
        revision + 1,
        "1.0.0",
        &original,
    )
    .await;
    assert_pin(&view(service.address, MEMORY).await, "1.0.0", &original);
    submit_and_wait(service.address, "restored-memory").await;
    assert_eq!(pinned_config(data, "restored-memory"), before_cutover);

    confirm(
        service.address,
        MEMORY,
        "disable",
        "disable-memory",
        revision + 2,
        "1.0.0",
        &original,
    )
    .await;
    let disabled = view(service.address, MEMORY).await;
    assert_eq!(disabled["revision"], revision + 3);
    assert_eq!(disabled["active_version"], Value::Null);
    assert_eq!(view(service.address, COMPANION).await, companion);
    submit_and_wait(service.address, "disabled-memory").await;
    let fallback = pinned_config(data, "disabled-memory");
    assert_ne!(fallback, before_cutover);
    service.stop().await;

    let service = start(data, trust, model_address).await;
    assert_eq!(view(service.address, MEMORY).await, disabled);
    assert_eq!(view(service.address, COMPANION).await, companion);
    submit_and_wait(service.address, "disabled-after-restart").await;
    assert_eq!(pinned_config(data, "disabled-after-restart"), fallback);
    assert_eq!(calls.load(Ordering::Acquire), 6);
    service.stop().await;
    model.abort();
}

fn observe_rankings(
    listener: tokio::net::TcpListener,
    calls: Arc<AtomicUsize>,
    entered: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
) -> JoinHandle<()> {
    let gate = Arc::new(Mutex::new(Some((entered, resume))));
    let model = Router::new().route("/v1/chat/completions", post(move |Json(input): Json<Value>| {
        let (calls, gate) = (Arc::clone(&calls), Arc::clone(&gate));
        async move {
            let call = calls.fetch_add(1, Ordering::AcqRel);
            let expected = match call {
                0 | 3 => &["a"][..],
                1 | 2 => &["b"][..],
                4 | 5 => &["a", "b"][..],
                _ => panic!("重复模型派发 {call}"),
            };
            let retrieval = input["messages"].as_array().unwrap().iter()
                .filter_map(|item| item["content"].as_str())
                .find(|text| text.starts_with("Retrieved memory")).unwrap();
            let citations: Vec<Value> = serde_json::from_str(retrieval.split_once('\n').unwrap().1).unwrap();
            let ids = citations.iter().map(|citation| citation["reference_id"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids, expected, "派发批次 {call}");
            assert_eq!(input["tools"][0]["function"]["name"], "uppercase", "伴随插件应保持活动");
            if call == 0 {
                // 模型已拿到旧检索结果，但旧 Turn 仍处于在途状态。
                let (entered, resume) = gate.lock().await.take().unwrap();
                entered.send(()).unwrap();
                resume.await.unwrap();
            }
            Json(json!({
                "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}],
                "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
            }))
        }
    }));
    tokio::spawn(async move { axum::serve(listener, model).await.unwrap() })
}

fn install_ranker(
    data: &Path,
    trust: &TrustedKeyRing,
    version: &str,
    output: &str,
    policy: &str,
) -> String {
    let bytes = signed_capability_fixture_with_policy(
        MEMORY,
        version,
        "memory",
        &["memory.rank"],
        output,
        policy,
    );
    install_package(data, trust, MEMORY, version, bytes)
}

fn install_package(
    data: &Path,
    trust: &TrustedKeyRing,
    plugin: &str,
    version: &str,
    bytes: Vec<u8>,
) -> String {
    let path = data.join(format!("{plugin}-{version}.zip"));
    std::fs::write(&path, &bytes).unwrap();
    install_local_plugin(data, &path, trust).unwrap();
    hex::encode(Sha256::digest(bytes))
}

struct RunningService {
    address: SocketAddr,
    signal: oneshot::Sender<()>,
    task: JoinHandle<io::Result<()>>,
}

impl RunningService {
    async fn stop(self) {
        self.signal.send(()).unwrap();
        timeout(Duration::from_secs(10), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

async fn start(data: &Path, trust: TrustedKeyRing, model_address: SocketAddr) -> RunningService {
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    let service = LocalService::open_with_runtime(
        data,
        loopback(),
        TOKEN,
        &profile,
        trust,
        async |service| {
            let tool = WasiTextBinding::parse("uppercase=fixture.tool-live@1.0.0").unwrap();
            let memory = WasiMemoryBinding::parse("fixture.memory-live@1.0.0").unwrap();
            service.configure_wasi(&[tool], Some(&memory)).await
        },
        |_| Ok(()),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let provider = LoopbackModelProvider::new(model_address, "fixture", None).unwrap();
    let (signal, stopped) = oneshot::channel();
    let task = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    RunningService {
        address,
        signal,
        task,
    }
}

fn assert_pin(view: &Value, version: &str, digest: &str) {
    assert_eq!(view["active_version"], version);
    assert_eq!(view["active_package_sha256"], digest);
}

async fn create_session(address: SocketAddr, id: &str) {
    let create = request(
        address,
        "POST",
        "/api/v1/sessions",
        &headers(),
        &json!({"session_id":id}).to_string(),
    )
    .await;
    assert!(create.starts_with("HTTP/1.1 201"), "{create}");
}

async fn submit_turn(address: SocketAddr, id: &str) {
    let admit = request(
        address,
        "POST",
        &format!("/api/v1/sessions/{id}/turns"),
        &headers(),
        &json!({"request_id":id,"idempotency_key":id,"input":"query","client_capabilities":[]})
            .to_string(),
    )
    .await;
    assert!(admit.starts_with("HTTP/1.1 202"), "{admit}");
}

async fn wait_completed(address: SocketAddr, id: &str) {
    timeout(Duration::from_secs(8), async {
        loop {
            let response = get(
                address,
                &format!("/api/v1/sessions/{id}/events"),
                &headers(),
            )
            .await;
            assert!(!response.contains("TurnFailed"), "{id}: {response}");
            if response.contains("TurnCompleted") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Turn {id} 未完成"));
}

async fn submit_and_wait(address: SocketAddr, id: &str) {
    create_session(address, id).await;
    submit_turn(address, id).await;
    wait_completed(address, id).await;
}

fn pinned_config(data: &Path, session: &str) -> String {
    let db = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    db.query_row("SELECT config_digest FROM turn_text_provider_bindings JOIN turns USING(turn_id) WHERE turns.session_id = ?1",
        [session], |row| row.get(0)).unwrap()
}
