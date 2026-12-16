//! 真实浏览器权限与持久审批通过 WS 进入同一个已授权的决定事务。

use super::*;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn websocket_decision_resumes_and_replays_through_http_without_repeating_the_effect() {
    exercise(Fault::WebSocketReview).await;
}

pub(super) async fn approve(
    address: SocketAddr,
    secret: &str,
    proof: &str,
    command: &str,
) -> Value {
    let launcher = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let created = request(
        address,
        "POST",
        "/api/v1/sessions",
        &launcher,
        r#"{"session_id":"other-ws-session"}"#,
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let payload: Value = serde_json::from_str(command).unwrap();
    for (session, csrf, status) in [
        ("artifact", None, 403),
        ("other-ws-session", Some(proof), 404),
    ] {
        let reply = decide(address, session, secret, csrf, &payload).await;
        assert_eq!(reply["type"], "error");
        assert_eq!(reply["request_id"], payload["request_id"]);
        assert_eq!(reply["payload"]["status"], status, "{reply}");
    }
    let mut stale = payload.clone();
    stale["turn_state_version"] = (payload["turn_state_version"].as_i64().unwrap() + 1).into();
    let conflict = decide(address, "artifact", secret, Some(proof), &stale).await;
    assert_eq!(conflict["payload"]["status"], 409, "{conflict}");
    let reply = decide(address, "artifact", secret, Some(proof), &payload).await;
    assert_eq!(reply["type"], "approval_resolved", "{reply}");
    assert_eq!(reply["request_id"], payload["request_id"]);
    assert_eq!(reply["payload"]["approval_id"], payload["approval_id"]);
    assert_eq!(reply["payload"]["state"], "resolved");
    let foreign_replay = decide(address, "other-ws-session", secret, Some(proof), &payload).await;
    assert_eq!(foreign_replay["payload"]["status"], 404, "{foreign_replay}");
    reply["payload"].clone()
}

async fn decide(
    address: SocketAddr,
    session: &str,
    token: &str,
    csrf: Option<&str>,
    payload: &Value,
) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut handshake = format!("ws://{address}/api/v1/sessions/{session}/events/ws")
            .into_client_request()
            .unwrap();
        handshake
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        handshake
            .headers_mut()
            .insert("origin", format!("http://{address}").parse().unwrap());
        if let Some(proof) = csrf {
            handshake
                .headers_mut()
                .insert("x-codeagent-csrf", proof.parse().unwrap());
        }
        let (mut socket, _) = connect_async(handshake).await.unwrap();
        let command = json!({"type":"approval_decision", "payload":payload});
        socket
            .send(Message::Text(command.to_string().into()))
            .await
            .unwrap();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            if value.get("type").is_some() {
                return value;
            }
        }
        panic!("未收到审批决定回执");
    })
    .await
    .unwrap()
}
