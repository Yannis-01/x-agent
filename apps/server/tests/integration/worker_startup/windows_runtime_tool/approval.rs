//! 签名审批等候原工具路由，原包恢复后无需再次提交审批。

use super::*;
use super::{super::http::http_with_bearer, retry::wait_for_state};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::device_credentials::TokenScope;
use std::sync::atomic::AtomicUsize;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn approved_turn_waits_for_exact_worker_to_return_then_resumes_once() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let (old, trust) = install(&data, "1.0.0");
    let (new, _) = install(&data, "2.0.0");
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{old}")).unwrap();
    let profile = Profile::from_yaml("test", "runtime:\n  artifact_tool_enabled: true\n").unwrap();
    let service = LocalService::open_with_runtime(
        &data,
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
    .unwrap()
    .with_checkpoint_key(core_bootstrap::mock_runtime::agent_loop::CheckpointSealKey::new([7; 32]));
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("review", "local-user", "fixture-review")
        .unwrap();
    let operator = devices
        .issue_token("review", &[TokenScope::Approve], Duration::from_secs(60))
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(req): Json<Value>| {
            let observed = Arc::clone(&observed);
            async move {
                let (finish_reason, message) = match observed.fetch_add(1, Ordering::AcqRel) {
                    0 => tool_call("save", "save_artifact", "已审批内容"),
                    1 => {
                        let messages = req["messages"].as_array().unwrap();
                        assert_eq!(messages.last().unwrap()["tool_call_id"], "save");
                        tool_call("upper", "uppercase", "hello")
                    }
                    2 => {
                        let messages = req["messages"].as_array().unwrap();
                        assert_eq!(messages.last().unwrap()["content"], "HELLO");
                        (
                            "stop",
                            json!({"role":"assistant","content":"旧版本续跑完成"}),
                        )
                    }
                    _ => panic!("审批续跑重复调用"),
                };
                Json(json!({
                    "choices":[{"index":0,"finish_reason":finish_reason,"message":message}],
                    "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
                }))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "approval", None)
        .unwrap()
        .with_artifact_tool();
    let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = service.artifact_gateway();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    let db_path = data.join("db/codeagent.sqlite");
    let store = SqliteStore::open(&db_path).unwrap();
    let revision = snapshot(address).await["revision"].as_u64().unwrap();
    submit(address, "requires-approval").await;
    const TURN: &str = "requires-approval-turn-1";
    let waiting = wait_for_state(&store, TURN, 0, "WaitingApproval").await;
    let approval: String = rusqlite::Connection::open(db_path)
        .unwrap()
        .query_row(
            "SELECT approval_id FROM approval_requests WHERE turn_id = ?1",
            [TURN],
            |row| row.get(0),
        )
        .unwrap();

    let disable = confirmed_body(
        address,
        LAUNCHER,
        "disable",
        "disable-worker",
        revision,
        "1.0.0",
        &old,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "disable", &disable).await,
        revision + 1,
    );
    let decision = json!({
        "request_id": "approve-after-disable",
        "idempotency_key": "approve-after-disable",
        "approval_id": approval,
        "turn_state_version": waiting,
        "decision": "approved",
    });
    let response = http_with_bearer(
        address,
        "POST",
        &format!("/api/v1/approvals/{approval}/respond"),
        &decision.to_string(),
        operator.expose_secret(),
    )
    .await;
    assert!(
        response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.1 202"),
        "{response}"
    );

    let change = confirmed_body(
        address,
        LAUNCHER,
        "upgrade",
        "other-package",
        revision + 1,
        "2.0.0",
        &new,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "upgrade", &change).await,
        revision + 2,
    );
    // 等过一次调度退避，确认已批准 Turn 不会消耗其他签名包。
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(calls.load(Ordering::Acquire), 1);
    let unchanged = store.load_turn(TURN).unwrap().unwrap();
    assert_eq!(
        (unchanged.state.as_str(), unchanged.state_version),
        ("WaitingApproval", waiting)
    );
    assert_eq!(
        std::fs::read_dir(data.join("artifacts")).unwrap().count(),
        0
    );

    let restore = confirmed_body(
        address,
        LAUNCHER,
        "upgrade",
        "exact-original",
        revision + 2,
        "1.0.0",
        &old,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "upgrade", &restore).await,
        revision + 3,
    );
    wait_for_state(&store, TURN, waiting, "Completed").await;
    assert_eq!(calls.load(Ordering::Acquire), 3);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    model.abort();
}

fn tool_call(id: &str, operation: &str, text: &str) -> (&'static str, Value) {
    (
        "tool_calls",
        json!({"role":"assistant","content":null,"tool_calls":[{
            "id":id,"type":"function","function":{"name":operation,"arguments":json!({"text":text}).to_string()}
        }]}),
    )
}
