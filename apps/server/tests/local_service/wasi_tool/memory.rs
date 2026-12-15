//! 签名动态记忆组件只能重排可信检索已经筛出的引用。

use super::*;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInstallationStore, PluginPackagePin,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::WasiMemoryBinding;
use std::path::Path;

fn fixture_trust() -> TrustedKeyRing {
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    trust
}

fn install_ranker(data: &Path, trust: &TrustedKeyRing, version: &str, reply: &str) {
    let archive = data.join(format!("ranker-{version}.zip"));
    std::fs::write(
        &archive,
        signed_capability_fixture("fixture.rank", version, "memory", &["memory.rank"], reply),
    )
    .unwrap();
    install_local_plugin(data, &archive, trust).unwrap();
}

async fn start_service(data: &Path, trust: TrustedKeyRing, version: &str) -> LocalService {
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    let binding = WasiMemoryBinding::parse(&format!("fixture.rank@{version}")).unwrap();
    let mut service =
        LocalService::open_with_installed_plugins(data, loopback(), TOKEN, &profile, trust)
            .await
            .unwrap();
    service.attach_wasi_memory(&binding).unwrap();
    service
}

pub(super) fn seed_memory(data: &Path) {
    const NOW: &str = "2026-11-22T00:00:00Z";
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    store
        .create_workspace("foreign", "other-owner", "other-root", "p", NOW)
        .unwrap();
    for (id, owner, workspace, contents) in [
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
            .insert_memory_document(id, owner, workspace, None, "fact", contents, id, "v1", NOW)
            .unwrap();
    }
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn wasi_memory_selects_scoped_candidates_and_bad_replies_fall_back() {
    for (reply, expected, revoke) in [
        (r#"{"indices":[1]}"#, &["b"][..], false),
        (r#"{"indices":[1,0]}"#, &["b", "a"][..], false),
        (r#"{"indices":[]}"#, &[][..], false),
        (r#"{"indices":[1,1]}"#, &["a", "b"][..], false),
        (r#"{"indices":[2]}"#, &["a", "b"][..], false),
        (
            r#"{"indices":[1],"snippets":["injected"]}"#,
            &["a", "b"][..],
            false,
        ),
        (r#"{"indices":[]}"#, &["a", "b"][..], true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path();
        let trust = fixture_trust();
        install_ranker(data, &trust, "1.0.0", reply);
        let service = start_service(data, trust.clone(), "1.0.0").await;
        if revoke {
            // 已编译组件收到撤销后退回宿主顺序，不执行能改变检索结果的包。
            let store =
                PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default())
                    .unwrap();
            let package = store
                .load_verified("fixture.rank", "1.0.0", &trust)
                .unwrap();
            store
                .revoke_installed(
                    "fixture.rank",
                    &PluginPackagePin::from(&package),
                    "incident",
                    &trust,
                )
                .unwrap();
        }

        let model_listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
        let model_address = model_listener.local_addr().unwrap();
        let (observed, observation) = oneshot::channel();
        let observed = Arc::new(std::sync::Mutex::new(Some(observed)));
        let model_router = Router::new().route("/v1/chat/completions", post(
            move |Json(input): Json<Value>| {
                observed.lock().unwrap().take().unwrap().send(input).unwrap();
                async { Json(json!({
                    "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}],
                    "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
                })) }
            },
        ));
        let model =
            tokio::spawn(async move { axum::serve(model_listener, model_router).await.unwrap() });
        let provider = LoopbackModelProvider::new(model_address, "fixture", None).unwrap();
        let addr = service.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let running =
            tokio::spawn(
                service.serve_with_loopback_model(provider, NoTools, None, async {
                    let _ = stopped.await;
                }),
            );
        let authorized =
            format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
        assert!(
            request(
                addr,
                "POST",
                "/api/v1/sessions",
                &authorized,
                r#"{"session_id":"memory"}"#
            )
            .await
            .starts_with("HTTP/1.1 201")
        );
        seed_memory(data);
        assert!(request(addr, "POST", "/api/v1/sessions/memory/turns", &authorized,
            r#"{"request_id":"r","idempotency_key":"k","input":"query","client_capabilities":[]}"#)
            .await.starts_with("HTTP/1.1 202"));
        let input = timeout(Duration::from_secs(8), observation)
            .await
            .unwrap()
            .unwrap();
        let messages = input["messages"].as_array().unwrap();
        let retrieval = messages
            .iter()
            .filter_map(|item| item["content"].as_str())
            .find(|content| content.starts_with("Retrieved memory"));
        if expected.is_empty() {
            assert!(retrieval.is_none(), "{reply}");
        } else {
            let retrieval = retrieval.expect("expected scoped retrieval");
            let citations: Vec<Value> =
                serde_json::from_str(retrieval.split_once('\n').unwrap().1).unwrap();
            let ids = citations
                .iter()
                .map(|citation| citation["reference_id"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids, expected, "{reply}");
            assert!(!retrieval.contains("forbidden") && !retrieval.contains("injected"));
        }
        stop.send(()).unwrap();
        running.await.unwrap().unwrap();
        model.abort();
    }
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn failed_turn_keeps_exact_wasi_memory_binding_across_restart() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let trust = fixture_trust();
    install_ranker(data, &trust, "1.0.0", r#"{"indices":[0]}"#);
    install_ranker(data, &trust, "2.0.0", r#"{"indices":[]}"#);

    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let model_address = listener.local_addr().unwrap();
    let total = Arc::new(AtomicUsize::new(0));
    let calls = total.clone();
    let router = Router::new().route("/v1/chat/completions", post(move || {
        let calls = calls.clone();
        async move {
            // 首次调用带有效用量失败，避免未知用量本身就阻止重试。
            let finish_reason = if calls.fetch_add(1, Ordering::AcqRel) == 0 {
                "length"
            } else {
                "stop"
            };
            Json(json!({
                "choices":[{"index":0,"finish_reason":finish_reason,"message":{"role":"assistant","content":"ok"}}],
                "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
            }))
        }
    }));
    let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let authorized = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    const TURN: &str = "memory-turn-1";
    let mut previous_version = 0;
    for (step, version) in ["1.0.0", "2.0.0", "1.0.0"].into_iter().enumerate() {
        let service = start_service(data, trust.clone(), version).await;
        let addr = service.local_addr().unwrap();
        let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
        let provider = LoopbackModelProvider::new(model_address, "fixture", None).unwrap();
        let (stop, stopped) = oneshot::channel();
        let running =
            tokio::spawn(
                service.serve_with_loopback_model(provider, NoTools, None, async {
                    let _ = stopped.await;
                }),
            );
        let admitted = if step == 0 {
            assert!(
                request(
                    addr,
                    "POST",
                    "/api/v1/sessions",
                    &authorized,
                    r#"{"session_id":"memory"}"#
                )
                .await
                .starts_with("HTTP/1.1 201")
            );
            seed_memory(data);
            request(addr, "POST", "/api/v1/sessions/memory/turns", &authorized,
                r#"{"request_id":"r","idempotency_key":"k","input":"query","client_capabilities":[]}"#).await
        } else {
            request(
                addr,
                "POST",
                &format!("/api/v1/turns/{TURN}/resume"),
                &authorized,
                &json!({
                    "request_id": format!("resume-{step}"),
                    "idempotency_key": format!("key-{step}"),
                    "state_version": previous_version,
                })
                .to_string(),
            )
            .await
        };
        assert!(admitted.starts_with("HTTP/1.1 202"), "{admitted}");
        let terminal = if step == 2 { "Completed" } else { "Failed" };
        previous_version = timeout(Duration::from_secs(8), async {
            loop {
                if let Some(turn) = store.load_turn(TURN).unwrap()
                    && turn.state == terminal
                    && turn.state_version > previous_version
                {
                    break turn.state_version;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "step {step}: expected {terminal}, got {:?}, model calls: {}",
                store
                    .load_turn(TURN)
                    .unwrap()
                    .map(|turn| (turn.state, turn.state_version)),
                total.load(Ordering::Acquire),
            )
        });
        assert_eq!(total.load(Ordering::Acquire), if step == 2 { 2 } else { 1 });
        stop.send(()).unwrap();
        running.await.unwrap().unwrap();
    }
    model.abort();
}
