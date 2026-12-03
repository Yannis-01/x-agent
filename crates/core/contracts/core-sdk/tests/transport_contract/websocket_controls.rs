//! 独立 WebSocket 对端交错发送领域事件和控制回执。

use super::*;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use core_contracts::EventCursor;
use core_sdk::EventSubscription;
use serde_json::Value;
use std::{future::Future, time::Duration};

const APPROVAL: &str = "approval-turn-0123456789abcdef0123456789abcdef";
const DEADLINE: Duration = Duration::from_secs(4);

#[tokio::test]
async fn approval_preserves_interleaved_events_and_advances_cursor_only_on_delivery() {
    let (client, mut stream, server) = peer(|mut socket| async move {
        send(&mut socket, event(1)).await;
        assert_eq!(
            command(&mut socket).await,
            json!({"type":"approval_decision","payload":{
                "request_id":"approve-request", "idempotency_key":"approve-key",
                "approval_id":APPROVAL, "turn_state_version":3, "decision":"approved",
            }})
        );
        send(&mut socket, event(2)).await;
        send(&mut socket, transient(1)).await;
        send(&mut socket, resolved("approve-request")).await;
        send(&mut socket, event(3)).await;
        socket.send(Message::Close(None)).await.unwrap();
    })
    .await;
    assert_eq!(next(&mut stream).await.sequence, Some(1));
    let reply = stream.respond_approval(&decision()).await.unwrap();
    assert_eq!(reply.approval_id, APPROVAL);
    assert_eq!(stream.cursor().sequence(), 1);
    assert_eq!(next(&mut stream).await.sequence, Some(2));
    assert_eq!(next(&mut stream).await.stream_sequence, Some(1));
    assert_eq!(stream.cursor().sequence(), 2);
    assert_eq!(next(&mut stream).await.sequence, Some(3));
    assert!(stream.next_event().await.unwrap().is_none());
    drop(client);
    server.abort();
}

#[tokio::test]
async fn rejected_resubscription_keeps_old_frames_and_successful_ack_rebases_replay() {
    let (_, mut stream, server) = peer(|mut socket| async move {
        send(&mut socket, event(1)).await;
        send(&mut socket, transient(1)).await;
        assert_eq!(
            command(&mut socket).await,
            json!({"type":"subscribe","payload":{"session_id":SESSION,"cursor":"s-test:99","request_id":"reject"}})
        );
        send(&mut socket, event(2)).await;
        send(&mut socket, json!({"type":"error","request_id":"reject","payload":{"code":"validation","status":400}})).await;
        assert_eq!(
            command(&mut socket).await,
            json!({"type":"subscribe","payload":{"session_id":SESSION,"cursor":"s-test:0","request_id":"replay"}})
        );
        send(&mut socket, event(3)).await;
        send(&mut socket, snapshot("replay", "s-test:0", 6)).await;
        send(&mut socket, event(1)).await;
        send(&mut socket, transient(1)).await;
        send(&mut socket, transient(2)).await;
        send(&mut socket, event(2)).await;
        assert_eq!(
            command(&mut socket).await,
            json!({"type":"subscribe","payload":{"session_id":SESSION,"cursor":null,"request_id":"restore"}})
        );
        send(&mut socket, snapshot("restore", "s-test:6", 6)).await;
        send(&mut socket, event(7)).await;
        socket.send(Message::Close(None)).await.unwrap();
    })
    .await;
    let session = SessionId::from(SESSION);
    assert_eq!(next(&mut stream).await.sequence, Some(1));
    assert_eq!(next(&mut stream).await.stream_sequence, Some(1));
    let foreign = EventCursor::new("foreign".into(), 1).unwrap();
    assert!(matches!(
        stream.resubscribe(&"foreign".into(), Some(&foreign)).await,
        Err(ClientError::Protocol(_))
    ));
    let impossible = EventCursor::new(session.clone(), 99).unwrap();
    assert!(matches!(
        stream.resubscribe(&"reject".into(), Some(&impossible)).await,
        Err(ClientError::Api(problem)) if problem.status == 400
    ));
    assert_eq!(stream.cursor().sequence(), 1);
    assert_eq!(next(&mut stream).await.sequence, Some(2));
    let zero = EventCursor::new(session, 0).unwrap();
    let reply = stream
        .resubscribe(&"replay".into(), Some(&zero))
        .await
        .unwrap();
    assert_eq!(reply.cursor, zero);
    assert_eq!(reply.snapshot.last_sequence, 6);
    assert_eq!(next(&mut stream).await.sequence, Some(1));
    assert_eq!(next(&mut stream).await.stream_sequence, Some(2));
    assert_eq!(next(&mut stream).await.sequence, Some(2));
    let reply = stream.resubscribe(&"restore".into(), None).await.unwrap();
    assert_eq!(reply.cursor.sequence(), 6);
    assert_eq!(stream.cursor(), &reply.cursor);
    assert_eq!(next(&mut stream).await.sequence, Some(7));
    assert!(stream.next_event().await.unwrap().is_none());
    server.abort();
}

#[tokio::test]
async fn snapshot_reply_cannot_skip_events_with_a_different_cursor() {
    let (_, mut stream, server) = peer(|mut socket| async move {
        let _ = command(&mut socket).await;
        send(&mut socket, event(1)).await;
        send(&mut socket, snapshot("wrong-cursor", "s-test:9", 5)).await;
    })
    .await;
    assert!(matches!(
        stream.resubscribe(&"wrong-cursor".into(), None).await,
        Err(ClientError::Protocol(_))
    ));
    assert_eq!(stream.cursor().sequence(), 0);
    assert_eq!(next(&mut stream).await.sequence, Some(1));
    assert!(stream.next_event().await.unwrap().is_none());
    server.abort();
}

#[tokio::test]
async fn pending_commit_receipts_use_bounded_buffer_without_advancing_cursor() {
    let (_, mut stream, server) = peer(|mut socket| async move {
        let _ = command(&mut socket).await;
        for sequence in 1..=257 {
            send(&mut socket, event(sequence)).await;
        }
    })
    .await;
    assert!(matches!(
        stream.respond_approval(&decision()).await,
        Err(ClientError::ResponseTooLarge)
    ));
    assert_eq!(stream.cursor().sequence(), 0);
    for sequence in 1..=256 {
        assert_eq!(next(&mut stream).await.sequence, Some(sequence));
    }
    assert!(stream.next_event().await.unwrap().is_none());
    server.abort();
}

#[tokio::test]
async fn wrong_receipt_correlation_never_rebases_or_acknowledges_the_pending_command() {
    let (_, mut stream, server) = peer(|mut socket| async move {
        let _ = command(&mut socket).await;
        send(&mut socket, event(1)).await;
        send(&mut socket, resolved("other-request")).await;
    })
    .await;
    assert!(matches!(
        stream.respond_approval(&decision()).await,
        Err(ClientError::Protocol(_))
    ));
    assert_eq!(stream.cursor().sequence(), 0);
    assert_eq!(next(&mut stream).await.sequence, Some(1));
    assert!(stream.next_event().await.unwrap().is_none());
    server.abort();
}

#[tokio::test]
async fn disconnect_without_ack_preserves_only_already_buffered_old_events() {
    let (_, mut stream, server) = peer(|mut socket| async move {
        let _ = command(&mut socket).await;
        send(&mut socket, event(1)).await;
        socket.send(Message::Close(None)).await.unwrap();
    })
    .await;
    assert!(matches!(
        stream.resubscribe(&"lost".into(), None).await,
        Err(ClientError::Protocol(_))
    ));
    assert_eq!(stream.cursor().sequence(), 0);
    assert_eq!(next(&mut stream).await.sequence, Some(1));
    assert!(stream.next_event().await.unwrap().is_none());
    server.abort();
}

#[tokio::test]
async fn cancelling_in_flight_resubscription_disconnects_before_an_unknown_rebase() {
    let (accepted, observed) = tokio::sync::oneshot::channel();
    let (disconnected, closed) = tokio::sync::oneshot::channel();
    let (_, mut stream, server) = peer(move |mut socket| async move {
        let _ = command(&mut socket).await;
        accepted.send(()).unwrap();
        assert!(!matches!(socket.recv().await, Some(Ok(Message::Text(_)))));
        disconnected.send(()).unwrap();
    })
    .await;
    {
        let id = "cancelled".into();
        let request = stream.resubscribe(&id, None);
        tokio::pin!(request);
        tokio::select! {
            result = &mut request => panic!("没有回执时请求不能完成: {:?}", result.err()),
            signal = tokio::time::timeout(DEADLINE, observed) => signal.unwrap().unwrap(),
        }
    }
    // 调用方即使不再读取订阅，服务端也应观测到连接已经释放。
    tokio::time::timeout(DEADLINE, closed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stream.cursor().sequence(), 0);
    assert!(
        tokio::time::timeout(DEADLINE, stream.next_event())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    server.abort();
}

fn decision() -> ApprovalDecision {
    ApprovalDecision {
        request_id: "approve-request".into(),
        idempotency_key: "approve-key".into(),
        approval_id: APPROVAL.into(),
        decision: ApprovalDecisionKind::Approved,
        turn_state_version: 3,
    }
}

fn resolved(request: &str) -> Value {
    json!({"type":"approval_resolved","request_id":request,"payload":{"approval_id":APPROVAL,"state":"resolved"}})
}

fn event(sequence: i64) -> Value {
    json!({"event_id":format!("durable-{sequence}"),"event_type":"TurnAccepted","event_version":1,
        "durability":"durable","session_id":SESSION,"sequence":sequence,"cursor":format!("{SESSION}:{sequence}"),
        "occurred_at":"2026-11-22T00:00:00Z","payload":null})
}

fn transient(sequence: i64) -> Value {
    json!({"event_id":format!("stream-{sequence}"),"event_type":"Token","event_version":1,
        "durability":"transient","session_id":SESSION,"stream_sequence":sequence,
        "occurred_at":"2026-11-22T00:00:00Z","payload":null})
}

fn snapshot(request: &str, cursor: &str, sequence: i64) -> Value {
    json!({"type":"snapshot","request_id":request,"payload":{"cursor":cursor,"snapshot":{
        "session_id":SESSION,"state":"Active","state_version":0,"last_sequence":sequence,
        "snapshot_id":null,"snapshot_json":null,"schema_version":null}}})
}

async fn peer<F, Fut>(serve: F) -> (Client, EventSubscription, JoinHandle<()>)
where
    F: FnOnce(WebSocket) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let serve = std::sync::Arc::new(std::sync::Mutex::new(Some(serve)));
    let route = get(move |upgrade: WebSocketUpgrade| {
        let serve = serve.lock().unwrap().take().unwrap();
        async move { upgrade.on_upgrade(serve) }
    });
    let (address, task) = listen(
        Router::new()
            .route("/api/v1/sessions/{id}/events/ws", route)
            .route(
                "/api/v1/sessions/{id}/snapshot",
                get(|| async {
                    Json(json!({"session_id": SESSION, "state":"Active",
                "state_version": 0, "last_sequence": 0}))
                }),
            ),
    )
    .await;
    let client = Client::connect(address, None).await.unwrap();
    let subscription = client
        .subscribe_events(&SESSION.into(), SubscriptionTransport::WebSocket, None)
        .await
        .unwrap()
        .subscription;
    (client, subscription, task)
}

async fn command(socket: &mut WebSocket) -> Value {
    let frame = tokio::time::timeout(DEADLINE, socket.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Text(text) = frame else {
        panic!("应收到控制帧: {frame:?}")
    };
    serde_json::from_str(&text).unwrap()
}

async fn send(socket: &mut WebSocket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn next(stream: &mut EventSubscription) -> core_sdk::Event {
    tokio::time::timeout(DEADLINE, stream.next_event())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}
