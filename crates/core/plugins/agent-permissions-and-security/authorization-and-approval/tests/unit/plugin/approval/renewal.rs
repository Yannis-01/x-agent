//! 已经交给调度器的续期命令若失去响应，不能据此推断事务回滚。

use super::*;

#[derive(Clone)]
struct TestKey;

#[derive(Debug)]
struct TestError;

#[tokio::test]
async fn disconnected_renewal_worker_reports_unknown_outcome_after_accepting_command() {
    let queue = RenewalQueue::<TestKey, TestError>::default();
    let mut pending = queue.attach(&TestKey).unwrap();
    let command = Renewal {
        previous_approval_id: "test".into(),
        input: RenewalInput {
            request_id: "request".into(),
            idempotency_key: "key".into(),
            turn_state_version: 1,
        },
    };
    let (result, ()) = tokio::join!(queue.submit(command), async {
        let received = pending.recv().await.unwrap();
        assert_eq!(received.command.as_record().request_id, "request");
        drop(received);
    });
    assert!(matches!(result, Err(RenewalSubmitError::OutcomeUnknown)));
}
