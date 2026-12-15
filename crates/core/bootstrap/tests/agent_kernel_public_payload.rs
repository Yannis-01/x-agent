//! 公开载荷回归：现有 HTTP 公开载荷逐字节不变。
//!
//! 公开 DTO 的规范 JSON 字节黄金值（session-controller 的受理回执、状态映射、
//! 中止布尔与错误响应按现有构造方式序列化，逐字节钉死）。
//!
//! SSE 公开载荷由 PR-5 发布协调器回归覆盖（本 PR 未改动发布链路）。


use core_wire::ErrorResponse;
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use core_wire::responses::session::{
    SessionStatusMap, SessionStatusMapValueValue, SessionStatusMapValueValueBusy,
    SessionStatusMapValueValueBusyType, SessionStatusMapValueValueIdle,
    SessionStatusMapValueValueIdleType, SessionStatusMapValueValueRequiresAction,
    SessionStatusMapValueValueRequiresActionType,
};

const AUTH: &str = "pr7-payload-test";

// ---- 黄金字节：公开 DTO 的规范 JSON 逐字节钉死 ----

#[test]
fn accepted_prompt_response_started_bytes_are_pinned() {
    // 与 session-controller api::prompt_async::accepted_prompt_response 的 Started 分支同构。
    let response = AcceptedPromptResponse {
        session_id: "session-1".to_owned(),
        prompt_id: "run-1".to_owned(),
        message_id: "message-1".to_owned(),
        status: AcceptedPromptResponseStatus::Started,
        workspace_id: "workspace-local".to_owned(),
        command_uuid: None,
    };
    let bytes = serde_json::to_vec(&response).expect("serialize");
    assert_eq!(
        bytes,
        br#"{"session_id":"session-1","prompt_id":"run-1","message_id":"message-1","status":"started","workspace_id":"workspace-local"}"#
    );
}

#[test]
fn accepted_prompt_response_queued_bytes_are_pinned() {
    let response = AcceptedPromptResponse {
        session_id: "session-1".to_owned(),
        prompt_id: String::new(),
        message_id: String::new(),
        status: AcceptedPromptResponseStatus::Queued,
        workspace_id: "workspace-local".to_owned(),
        command_uuid: Some("sub-1".to_owned()),
    };
    let bytes = serde_json::to_vec(&response).expect("serialize");
    assert_eq!(
        bytes,
        br#"{"session_id":"session-1","prompt_id":"","message_id":"","status":"queued","workspace_id":"workspace-local","commandUuid":"sub-1"}"#
    );
}

#[test]
fn session_status_map_bytes_are_pinned() {
    // 与 session-controller api::status 的三个投影分支同构。
    let mut map = SessionStatusMap::new();
    map.insert(
        "session-b".to_owned(),
        SessionStatusMapValueValue::Idle(SessionStatusMapValueValueIdle {
            field_type: SessionStatusMapValueValueIdleType::Idle,
        }),
    );
    map.insert(
        "session-a".to_owned(),
        SessionStatusMapValueValue::Busy(SessionStatusMapValueValueBusy {
            field_type: SessionStatusMapValueValueBusyType::Busy,
        }),
    );
    map.insert(
        "session-c".to_owned(),
        SessionStatusMapValueValue::RequiresAction(SessionStatusMapValueValueRequiresAction {
            field_type: SessionStatusMapValueValueRequiresActionType::RequiresAction,
            details: None,
        }),
    );
    let bytes = serde_json::to_vec(&map).expect("serialize");
    assert_eq!(
        bytes,
        br#"{"session-a":{"type":"busy"},"session-b":{"type":"idle"},"session-c":{"type":"requires_action"}}"#
    );
}

#[test]
fn abort_and_error_payload_bytes_are_pinned() {
    // abort 成功响应是裸布尔。
    assert_eq!(serde_json::to_vec(&false).expect("serialize"), b"false");
    assert_eq!(serde_json::to_vec(&true).expect("serialize"), b"true");

    // validation 错误（invalid session id 分支）。
    let validation = ErrorResponse::new("validation", "invalid session id", false);
    assert_eq!(
        serde_json::to_vec(&validation).expect("serialize"),
        br#"{"type":"https://codeagent/errors/validation","title":"validation","status":400,"code":"validation","detail":"invalid session id","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );

    // 未鉴别错误（unauthenticated 分支，401 覆盖）。
    let unauthenticated =
        ErrorResponse::new("permission_denied", "Bearer token required", false).with_status(401u16);
    assert_eq!(
        serde_json::to_vec(&unauthenticated).expect("serialize"),
        br#"{"type":"https://codeagent/errors/permission_denied","title":"permission denied","status":401,"code":"permission_denied","detail":"Bearer token required","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );

    // 空 parts 与非法 JSON 的固定文案。
    let empty_parts = ErrorResponse::new("validation", "prompt parts must not be empty", false);
    assert_eq!(
        serde_json::to_vec(&empty_parts).expect("serialize"),
        br#"{"type":"https://codeagent/errors/validation","title":"validation","status":400,"code":"validation","detail":"prompt parts must not be empty","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );
    let invalid_json = ErrorResponse::new("validation", "invalid JSON request body", false);
    assert_eq!(
        serde_json::to_vec(&invalid_json).expect("serialize"),
        br#"{"type":"https://codeagent/errors/validation","title":"validation","status":400,"code":"validation","detail":"invalid JSON request body","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );
}

// ---- 端到端：kernel 开启／关闭的公开响应字节一致 ----
