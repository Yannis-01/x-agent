//! 用户轮次提交端口是对象安全的，Service 槽原样转发请求并返回接纳回执。

use cordis_rs::Service;
use skill_command_contracts::{
    UserTurnReceipt, UserTurnRequest, UserTurnSubject, UserTurnSubmission,
    UserTurnSubmissionService,
};
use std::{future::Future, pin::Pin, sync::Arc};

struct Recording {
    seen: Arc<std::sync::Mutex<Vec<UserTurnRequest>>>,
    receipt: UserTurnReceipt,
}

impl UserTurnSubmission for Recording {
    fn submit(
        &self,
        request: UserTurnRequest,
    ) -> Pin<Box<dyn Future<Output = UserTurnReceipt> + Send + '_>> {
        self.seen.lock().unwrap().push(request);
        let receipt = self.receipt.clone();
        Box::pin(async move { receipt })
    }
}

fn assert_object_safe(_: &dyn UserTurnSubmission) {}

#[tokio::test]
async fn service_forwards_the_request_and_returns_an_accepted_receipt() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let backend = Recording {
        seen: Arc::clone(&seen),
        receipt: UserTurnReceipt::Accepted {
            turn_id: Some("turn-1".to_owned()),
        },
    };
    assert_object_safe(&backend);
    let service = UserTurnSubmissionService::new(backend);

    let receipt = service
        .submit(UserTurnRequest {
            subject: UserTurnSubject::Device {
                owner_id: "local-user".to_owned(),
            },
            session_id: "session-1".to_owned(),
            idempotency_key: "key-1".to_owned(),
            input: "expanded prompt".to_owned(),
        })
        .await;

    assert!(matches!(
        receipt,
        UserTurnReceipt::Accepted {
            turn_id: Some(turn_id)
        } if turn_id == "turn-1"
    ));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].subject,
        UserTurnSubject::Device {
            owner_id: "local-user".to_owned()
        }
    );
    assert_eq!(seen[0].session_id, "session-1");
    assert_eq!(seen[0].idempotency_key, "key-1");
    assert_eq!(seen[0].input, "expanded prompt");
}

#[tokio::test]
async fn service_passes_a_rejection_through_unchanged() {
    let body = serde_json::json!({
        "code": "queue_full",
        "detail": "session queue is full",
        "retryable": true,
        "details": { "queue_capacity": "8" }
    });
    let service = UserTurnSubmissionService::new(Recording {
        seen: Arc::new(std::sync::Mutex::new(Vec::new())),
        receipt: UserTurnReceipt::Rejected {
            status: 429,
            body: body.clone(),
        },
    });

    let receipt = service
        .submit(UserTurnRequest {
            subject: UserTurnSubject::Launcher,
            session_id: "session-1".to_owned(),
            idempotency_key: "key-2".to_owned(),
            input: "expanded prompt".to_owned(),
        })
        .await;

    assert!(matches!(
        receipt,
        UserTurnReceipt::Rejected { status: 429, body: actual } if actual == body
    ));
}

#[test]
fn service_name_is_stable() {
    assert_eq!(UserTurnSubmissionService::NAME, "codeagent.turn.submission");
}
