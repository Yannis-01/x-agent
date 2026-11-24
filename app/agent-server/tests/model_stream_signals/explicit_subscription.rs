//! 同一 WebSocket 重订后继续计数实时信号，持久位置由新回执决定。

use super::*;
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn explicit_resubscribe_keeps_the_connection_stream_sequence() {
    let directory = tempfile::tempdir().unwrap();
    let mut model = model::Model::start().await;
    let service = start_service(directory.path(), model.address).await;
    let address = service.addr;
    let service = service.serve();
    create_session(address, SESSION).await;
    let mut socket = ws(address, SESSION, LAUNCHER, 0).await;
    let turn = submit(address).await;
    model.entered().await;
    let version = active_turn_version(directory.path(), &turn);
    model.token("before resubscribe").await;
    loop {
        let frame = ws_frame(&mut socket).await;
        if frame.body["event_type"] == "Token" {
            frame.assert_token(SESSION, &turn, "before resubscribe", 1, 1, version);
            break;
        }
    }

    socket
        .send(Message::Text(
            json!({
                "type":"subscribe", "payload":{"session_id":SESSION,"cursor":format!("{SESSION}:0")}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    loop {
        let reply = ws_frame(&mut socket).await;
        if reply.body.get("type").is_some() {
            assert_eq!(reply.body["type"], "snapshot");
            assert_eq!(reply.body["payload"]["cursor"], format!("{SESSION}:0"));
            break;
        }
    }
    model.token("after resubscribe").await;
    loop {
        let frame = ws_frame(&mut socket).await;
        if frame.body["event_type"] == "Token" {
            frame.assert_token(SESSION, &turn, "after resubscribe", 2, 2, version);
            break;
        }
    }
    model.finish().await;
    loop {
        let frame = ws_frame(&mut socket).await;
        if frame.body["event_type"] == "TurnCompleted" {
            assert_eq!(frame.body["turn_id"], turn);
            break;
        }
    }
    drop(socket);
    service.stop().await;
}
