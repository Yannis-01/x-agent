use authorization_and_approval_contracts::{
    LinkedApprovalState, ReadyApproval, RuntimeApprovalStoreError,
};
use codeagent_plugin_authorization_and_approval::plugin::approval::ready::ReadyApprovals;
use core_contracts::TurnId;

#[tokio::test(flavor = "current_thread")]
async fn ready_scan_retries_failed_reads_and_matches_only_the_waiting_version() {
    let mut ready = ReadyApprovals::new();
    let turn = TurnId::from("turn");
    ready.scan(true, || Err(RuntimeApprovalStoreError::Unavailable));
    ready.complete().await;
    assert!(!ready.is_pending());
    assert_eq!(ready.disposition(&turn, 2), None);

    ready.scan(true, || {
        Ok(vec![ReadyApproval {
            turn_id: "turn".into(),
            waiting_version: 2,
            state: LinkedApprovalState::Approved,
        }])
    });
    ready.complete().await;
    assert_eq!(
        ready.disposition(&turn, 2),
        Some(LinkedApprovalState::Approved)
    );
    assert_eq!(ready.disposition(&turn, 3), None);

    ready.scan(true, || Ok(Vec::new()));
    ready.complete().await;
    assert_eq!(ready.disposition(&turn, 2), None);
}

#[tokio::test(flavor = "current_thread")]
async fn failed_refresh_withdraws_previously_cached_disposition() {
    fn approved() -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError> {
        Ok(vec![ReadyApproval {
            turn_id: "turn".into(),
            waiting_version: 2,
            state: LinkedApprovalState::Approved,
        }])
    }
    let turn = TurnId::from("turn");
    let mut ready = ReadyApprovals::new();
    ready.scan(true, approved);
    ready.complete().await;
    assert_eq!(
        ready.disposition(&turn, 2),
        Some(LinkedApprovalState::Approved)
    );
    ready.scan(true, || Err(RuntimeApprovalStoreError::Unavailable));
    ready.complete().await;
    assert_eq!(ready.disposition(&turn, 2), None);
    ready.scan(true, approved);
    ready.complete().await;
    assert_eq!(
        ready.disposition(&turn, 2),
        Some(LinkedApprovalState::Approved)
    );
}
