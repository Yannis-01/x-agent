//! 验证真实 Turn 写入与在线切换共用同一份业务状态和签名包身份。

use super::*;
use codeagent_plugin_session_management::storage::{PluginStatePin, SqliteStore};

const COUNTER: &[u8] = br#"{"type":"object","properties":{"counter":{"type":"integer"}},"required":["counter"],"additionalProperties":false}"#;
pub(super) const COUNT: &[u8] = br#"{"type":"object","properties":{"count":{"type":"integer"}},"required":["count"],"additionalProperties":false}"#;
const STALE_TURN: &str = "stale-stateful-v1";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn stateful_tool_migrates_latest_business_state_and_preserves_each_package_head() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (old, trust) = install_stateful(data, "1.0.0", COUNTER);
    let (new, _) = install_stateful(data, "2.0.0", COUNT);
    let pin = format!("fixture.worker@1.0.0#{old}");
    let seed = data.join("initial.json");
    std::fs::write(&seed, br#"{"counter":7}"#).unwrap();
    core_bootstrap::initialize_local_worker_state(
        data,
        &WorkerBinding::parse(&pin).unwrap(),
        &seed,
        trust.clone(),
    )
    .unwrap();
    let binding = WorkerBinding::parse_stateful_text_tool(&format!("uppercase={pin}")).unwrap();
    let profile = Profile::default();
    let service = LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
        async |service| {
            service
                .attach_installed_online_worker(binding, &profile)
                .await
        },
        |_| Ok(()),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None).unwrap();
    let (entered, stale_model_entered) = oneshot::channel();
    let (resume_stale_model, resume) = oneshot::channel();
    let stale_model_gate = Arc::new(Mutex::new(Some((entered, resume))));
    let model = tokio::spawn(async move {
        let routes = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(request): Json<Value>| {
                let gate = Arc::clone(&stale_model_gate);
                async move {
                    let stale = request["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|message| {
                            message["role"] == "user" && message["content"] == STALE_TURN
                        });
                    if stale && let Some((entered, resume)) = gate.lock().await.take() {
                        entered.send(()).unwrap();
                        resume.await.unwrap();
                    }
                    stateful::model_reply(Json(request)).await
                }
            }),
        );
        axum::serve(listener, routes).await.unwrap();
    });
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    let old_schema = hex::encode(Sha256::digest(COUNTER));
    let new_schema = hex::encode(Sha256::digest(COUNT));
    let old_pin = pin_for("1.0.0", &old, &old_schema);
    let new_pin = pin_for("2.0.0", &new, &new_schema);

    let revision = snapshot(address).await["revision"].as_u64().unwrap();
    complete(address, "stateful-v1").await;
    assert_state(&store, old_pin, 1, br#"{"counter":8}"#);
    submit(address, STALE_TURN).await;
    timeout(Duration::from_secs(8), stale_model_entered)
        .await
        .unwrap()
        .unwrap();

    select(
        address,
        "upgrade",
        "switch-stateful-to-v2",
        revision,
        "2.0.0",
        &new,
    )
    .await;
    // 迁移转换的是上一笔真实工具调用写入的 counter=8。
    assert_state(&store, new_pin, 0, br#"{"count":9}"#);
    resume_stale_model.send(()).unwrap();
    verify_stale_turn_stopped(address).await;
    assert_state(&store, old_pin, 1, br#"{"counter":8}"#);
    assert_state(&store, new_pin, 0, br#"{"count":9}"#);
    complete(address, "stateful-v2").await;
    assert_state(&store, new_pin, 1, br#"{"count":10}"#);

    select(
        address,
        "rollback",
        "restore-stateful-v1",
        revision + 1,
        "1.0.0",
        &old,
    )
    .await;
    assert_state(&store, old_pin, 1, br#"{"counter":8}"#);
    complete(address, "stateful-v1-restored").await;
    assert_state(&store, old_pin, 2, br#"{"counter":9}"#);
    assert_state(&store, new_pin, 1, br#"{"count":10}"#);

    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    model.abort();
}

async fn verify_stale_turn_stopped(address: SocketAddr) {
    let path = format!("/api/v1/sessions/{STALE_TURN}/events");
    timeout(Duration::from_secs(8), async {
        loop {
            let events = http(address, "GET", &path, "").await;
            assert!(!events.contains("TurnCompleted"), "{events}");
            if events.contains("TurnFailed") || events.contains("TurnPaused") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

async fn complete(address: SocketAddr, session: &str) {
    submit(address, session).await;
    verify_completion(address, session).await;
}

async fn select(
    address: SocketAddr,
    action: &str,
    request: &str,
    revision: u64,
    version: &str,
    digest: &str,
) {
    let body = confirmed_body(
        address, LAUNCHER, action, request, revision, version, digest,
    )
    .await;
    assert_applied(manage(address, LAUNCHER, action, &body).await, revision + 1);
}

pub(super) fn install_stateful(
    data: &Path,
    version: &str,
    schema: &[u8],
) -> (String, TrustedKeyRing) {
    let (archive, trust) = signed_worker_archive(
        data,
        version,
        "uppercase",
        WorkerFixtureOptions {
            exit_after_probe: false,
            streaming: false,
            omit_health: false,
            replace_policy: "allowlisted",
            state_schema: Some(schema),
        },
    );
    let file = data.join(format!("stateful-{version}.zip"));
    std::fs::write(&file, &archive).unwrap();
    install_local_plugin(data, &file, &trust).unwrap();
    (hex::encode(Sha256::digest(&archive)), trust)
}

fn pin_for<'a>(version: &'a str, digest: &'a str, schema: &'a str) -> PluginStatePin<'a> {
    PluginStatePin {
        plugin_id: "fixture.worker",
        plugin_version: version,
        package_sha256: digest,
        schema_sha256: schema,
    }
}

fn assert_state(store: &SqliteStore, pin: PluginStatePin<'_>, revision: i64, expected: &[u8]) {
    let saved = store.load_plugin_business_state(pin).unwrap().unwrap();
    assert_eq!(saved.revision, revision);
    assert_eq!(saved.state.json, expected);
}
