//! 使用签名组件验证同包多能力共享常规熔断与合成复探。

use super::*;

const PLUGIN: &str = "fixture.wasi-circuit";

#[path = "health_circuit_rollback.rs"]
mod rollback;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_trap_trips_all_capabilities_of_the_exact_package_then_recovers() {
    let fixture = rollback::Fixture::start(2).await;
    let address = fixture.address;
    let store = &fixture.store;

    assert_eq!(view(address, PLUGIN).await["wasi_health"]["state"], "ready");
    submit_and_wait(address, store, "trip", "Failed").await;
    let opened = view(address, PLUGIN).await;
    assert_eq!(opened["active_package_sha256"], fixture.pins[0]);
    assert_eq!(
        opened["wasi_health"],
        json!({"managed":true,"state":"unavailable","exhausted_resource":null})
    );
    // 两个导出选择共享精确包。第一条调用陷阱后，另一条正常调用也无法穿过熔断。
    submit_and_wait(address, store, "during", "Failed").await;
    timeout(Duration::from_secs(8), async {
        loop {
            if view(address, PLUGIN).await["wasi_health"]["state"] == "ready" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    submit_and_wait(address, store, "after", "Completed").await;
    fixture.stop().await;
}

async fn model_reply(Json(input): Json<Value>) -> Json<Value> {
    let messages = input["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let (finish_reason, message) = if last["role"] == "tool" {
        assert_eq!(last["content"], "fixture response");
        ("stop", json!({"role":"assistant","content":"ok"}))
    } else {
        let (operation, text) = if last["content"] == "trip" {
            ("uppercase", "x".repeat(2048))
        } else {
            ("count_characters", "short".to_owned())
        };
        (
            "tool_calls",
            json!({"role":"assistant","content":null,"tool_calls":[{
                "id":"circuit-call","type":"function","function":{
                    "name":operation,"arguments":json!({"text":text}).to_string()
                }
            }]}),
        )
    };
    Json(
        json!({"choices":[{"index":0,"finish_reason":finish_reason,"message":message}],
        "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}}),
    )
}

async fn submit_and_wait(address: SocketAddr, store: &SqliteStore, id: &str, expected: &str) {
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
    let response = request(
        address,
        "POST",
        &format!("/api/v1/sessions/{id}/turns"),
        &headers,
        &json!({"request_id":id,"idempotency_key":id,"input":id}).to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    timeout(Duration::from_secs(8), async {
        loop {
            if let Some(turn) = store.load_turn(&format!("{id}-turn-1")).unwrap()
                && matches!(turn.state.as_str(), "Completed" | "Failed")
            {
                assert_eq!(turn.state, expected);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
