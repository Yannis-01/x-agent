//! 13 类协议消息中新增的 7 类：标签与必填字段必须稳定。

use agent_team_contracts::team::{
    ApprovalReply, PlanApprovalResult, StructuredMessage,
};
use serde_json::json;

#[test]
fn permission_messages_round_trip() {
    let request = StructuredMessage::PermissionRequest {
        request_id: "req-1".to_owned(),
        member: "worker".to_owned(),
        color: "blue".to_owned(),
        tool: "Bash".to_owned(),
        input: json!({"command": "cargo test"}),
    };
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["type"], "permission_request");
    assert_eq!(value["request_id"], "req-1");
    assert_eq!(
        serde_json::from_value::<StructuredMessage>(value).unwrap(),
        request
    );

    let response = StructuredMessage::PermissionResponse {
        request_id: "req-1".to_owned(),
        reply: ApprovalReply::Always,
    };
    let value = serde_json::to_value(&response).unwrap();
    assert_eq!(value["type"], "permission_response");
    assert_eq!(value["reply"], "always");
}

#[test]
fn exec_env_messages_round_trip() {
    let request = StructuredMessage::ExecEnvPermissionRequest {
        request_id: "req-2".to_owned(),
        member: "worker".to_owned(),
        resource: "example.com".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&request).unwrap()["type"],
        "exec_env_permission_request"
    );

    let response = StructuredMessage::ExecEnvPermissionResponse {
        request_id: "req-2".to_owned(),
        allowed: false,
    };
    let value = serde_json::to_value(&response).unwrap();
    assert_eq!(value["type"], "exec_env_permission_response");
    assert_eq!(value["allowed"], false);
}

#[test]
fn plan_messages_round_trip() {
    let request = StructuredMessage::PlanApprovalRequest {
        request_id: "req-3".to_owned(),
        member: "worker".to_owned(),
        plan: "1. read\n2. edit".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&request).unwrap()["type"],
        "plan_approval_request"
    );

    let response = StructuredMessage::PlanApprovalResponse {
        request_id: "req-3".to_owned(),
        result: PlanApprovalResult::Approve,
        feedback: None,
    };
    let value = serde_json::to_value(&response).unwrap();
    assert_eq!(value["type"], "plan_approval_response");
    assert_eq!(value["result"], "approve");
}

#[test]
fn shutdown_approval_round_trips() {
    let message = StructuredMessage::ShutdownApproval {
        request_id: "req-4".to_owned(),
    };
    let value = serde_json::to_value(&message).unwrap();
    assert_eq!(value["type"], "shutdown_approval");
    assert_eq!(value["request_id"], "req-4");
}
