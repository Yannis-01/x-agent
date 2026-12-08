//! 审批契约的对外取值：答复选择的序列化名、失败原因的 `Display` 文案，以及默认端口的拒绝行为。
//!
//! 这个套件只依赖契约本身（不依赖插件实现）：序列化名与文案是契约的一部分，改动它们等于改动
//! 消费方看到的东西，因此逐字钉住。

use std::sync::Arc;

use agent_coordination_contracts::approval::{
    ApprovalChoice, ApprovalReplyError, ApprovalReplyPort, UnavailableApprovalReply,
};

#[test]
fn approval_choices_serialise_as_snake_case_names() {
    assert_eq!(
        serde_json::to_string(&ApprovalChoice::Once).unwrap(),
        "\"once\""
    );
    assert_eq!(
        serde_json::to_string(&ApprovalChoice::Always).unwrap(),
        "\"always\""
    );
    assert_eq!(
        serde_json::to_string(&ApprovalChoice::Reject).unwrap(),
        "\"reject\""
    );
}

#[test]
fn approval_choices_round_trip_through_json() {
    for choice in [
        ApprovalChoice::Once,
        ApprovalChoice::Always,
        ApprovalChoice::Reject,
    ] {
        let encoded = serde_json::to_string(&choice).unwrap();
        let decoded: ApprovalChoice = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, choice);
    }
}

#[test]
fn approval_reply_errors_carry_their_display_text() {
    assert_eq!(
        ApprovalReplyError::Unavailable.to_string(),
        "the approval service is unavailable"
    );
    assert_eq!(
        ApprovalReplyError::NotFound {
            request_id: "request-1".to_owned(),
        }
        .to_string(),
        "approval request request-1 was not found"
    );
    assert_eq!(
        ApprovalReplyError::Conflict.to_string(),
        "the approval request changed concurrently"
    );
    assert_eq!(
        ApprovalReplyError::InvalidInput {
            detail: "the choice does not match the card".to_owned(),
        }
        .to_string(),
        "invalid approval reply: the choice does not match the card"
    );
}

#[test]
fn the_unavailable_port_rejects_every_reply() {
    let port: Arc<dyn ApprovalReplyPort> = Arc::new(UnavailableApprovalReply);

    for choice in [
        ApprovalChoice::Once,
        ApprovalChoice::Always,
        ApprovalChoice::Reject,
    ] {
        let error = port
            .reply("request-1", choice)
            .expect_err("the default port has no approval service to forward to");
        assert_eq!(
            error,
            ApprovalReplyError::Unavailable,
            "the absence of the approval service is the only answer this port gives"
        );
    }
}
