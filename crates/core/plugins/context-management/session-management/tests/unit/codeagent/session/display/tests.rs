//! 展示视角的存在性：转录端口读到空记录时必须复核会话是否存在。

use super::*;
use crate::support::{InMemoryBackend, transcript_service_with_pending};

/// 不存在的会话：空记录不能当作「存在但没有消息」，展示视角返回 `NotFound`。
#[tokio::test]
async fn an_absent_session_is_not_found() {
    let backend = InMemoryBackend::new();
    let (transcript, _pending) = transcript_service_with_pending(&backend);
    let session_id = SessionId::from("missing");

    assert!(matches!(
        pre_compact_messages(&transcript, &session_id, None).await,
        Err(SessionError::NotFound)
    ));
}

/// 存在的会话（这里种一条 init 条目）：空记录复核为存在后照常返回消息列表。
#[tokio::test]
async fn an_existing_session_reads_its_transcript() {
    let backend = InMemoryBackend::new();
    let (transcript, _pending) = transcript_service_with_pending(&backend);
    let session_id = SessionId::from("existing");
    backend.seed(
        &session_id,
        vec![serde_json::json!({
            "type": "system",
            "isMeta": true,
            "uuid": "init-uuid",
            "session_id": session_id.as_str(),
            "parent_uuid": serde_json::Value::Null,
            "timestamp": "2026-12-01T00:00:00.000Z",
            "cwd": "/proj",
            "message": {
                "role": "system",
                "subtype": "init",
                "sessionId": session_id.as_str(),
                "cwd": "/proj",
                "permissionMode": "default",
                "workspaceId": serde_json::Value::Null,
                "parentSessionId": serde_json::Value::Null,
                "version": "0.0.0-test",
            },
        })],
    );

    // init 条目不是消息：存在性复核通过后返回空列表，而不是 NotFound。
    let messages = pre_compact_messages(&transcript, &session_id, None)
        .await
        .expect("existing session reads its transcript");
    assert!(messages.is_empty());
}
