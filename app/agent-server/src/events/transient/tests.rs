//! 校验丢弃、连接序号、作用域和发布租约边界。

use super::*;
use agent_contracts::ToolProgressPhase;
use serde_json::Value;
use std::time::{Duration, Instant};

#[tokio::test]
async fn signals_match_both_owner_and_session_and_new_connections_start_fresh() {
    let hub = TransientHub::default();
    let mut first = hub.subscribe("owner".into(), "session".into());
    let mut same_session = context("other-owner", "session");
    let mut same_owner = context("owner", "other-session");
    let mut own = context("owner", "session");
    let _foreign_principal = hub.bind(&mut same_session, 2).unwrap();
    let _foreign_session = hub.bind(&mut same_owner, 2).unwrap();
    let keep = hub.bind(&mut own, 2).unwrap();
    same_session.emit_token("foreign principal");
    same_owner.emit_token("foreign session");
    own.emit_token("first");
    let first_frame = frame(&mut first).await;
    assert_eq!(first_frame["stream_sequence"], 1);
    assert_eq!(first_frame["payload"]["text"], "first");
    assert_eq!(first_frame["payload"]["token_index"], 1);
    assert_eq!(first_frame["payload"]["turn_state_version"], 2);
    assert_eq!(first_frame["event_type"], "Token");
    assert_eq!(first_frame["turn_id"], "turn");
    assert!(first_frame.get("cursor").is_none());
    assert!(first_frame.get("sequence").is_none());

    let mut second = hub.subscribe("owner".into(), "session".into());
    assert!(matches!(
        second.channel.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    own.emit_tool_progress("uppercase", ToolProgressPhase::Started);
    let first_frame = frame(&mut first).await;
    let second_frame = frame(&mut second).await;
    assert_eq!(first_frame["event_id"], second_frame["event_id"]);
    assert_eq!(first_frame["stream_sequence"], 2);
    assert_eq!(second_frame["stream_sequence"], 1);
    assert_eq!(second_frame["event_type"], "ToolProgress");
    assert_eq!(second_frame["payload"]["phase"], "started");
    assert_eq!(second_frame["payload"]["operation"], "uppercase");

    let clone = own.clone();
    drop(keep);
    clone.emit_token("late");
    assert!(matches!(
        second.channel.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn slow_consumers_drop_old_signals_and_frames_keep_utf8_boundaries() {
    let hub = TransientHub::default();
    let mut late = hub.subscribe("owner".into(), "session".into());
    let mut own = context("owner", "session");
    let _keep = hub.bind(&mut own, 3).unwrap();
    for n in 0..CAPACITY * 8 {
        own.emit_token(&n.to_string());
    }
    assert_eq!(
        frame(&mut late).await["payload"]["text"],
        (CAPACITY * 7).to_string()
    );
    let mut live = hub.subscribe("owner".into(), "session".into());
    own.emit_token(&"x".repeat(MAX_UPDATE_BYTES + 1));
    let text = "你".repeat(MAX_TOKEN_BYTES / 3 + 1);
    own.emit_token(&text);
    let first = frame(&mut live).await;
    let second = frame(&mut live).await;
    // 超限片段不可发送，后续索引须暴露同一尝试的缺口。
    assert_eq!(first["payload"]["token_index"], CAPACITY * 8 + 2);
    let prefix = first["payload"]["text"].as_str().unwrap();
    let suffix = second["payload"]["text"].as_str().unwrap();
    assert!(prefix.len() <= MAX_TOKEN_BYTES);
    assert_eq!(format!("{prefix}{suffix}"), text);
}

#[tokio::test]
async fn midsession_subscription_recognizes_undelivered_prefix() {
    let hub = TransientHub::default();
    let mut own = context("owner", "session");
    let _keep = hub.bind(&mut own, 7).unwrap();
    own.emit_token("prefix without listeners");
    let mut joined = hub.subscribe("owner".into(), "session".into());
    own.emit_token("suffix");
    let signal = frame(&mut joined).await;
    assert_eq!(signal["stream_sequence"], 1);
    assert_eq!(signal["payload"]["turn_state_version"], 7);
    assert_eq!(signal["payload"]["token_index"], 2);
    assert_eq!(signal["payload"]["text"], "suffix");
}

fn context(owner: &str, session: &str) -> CallContext {
    let mut call = CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        owner.into(),
    );
    call.session_id = Some(session.into());
    call.turn_id = Some("turn".into());
    call
}

async fn frame(receiver: &mut Receiver) -> Value {
    let signal = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    serde_json::to_value(signal.wire()).unwrap()
}
