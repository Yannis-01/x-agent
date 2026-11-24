use super::*;
use agent_contracts::{VerifiedEventReadError, VerifiedEventReader};

#[test]
fn verified_read_contract_preserves_storage_records_and_recovery_evidence() {
    let store = fixture();
    let reader: &dyn VerifiedEventReader = &store;
    assert_eq!(reader.event_head("healthy").unwrap(), Some(1));
    assert!(reader.event_position_exists("healthy", 1).unwrap());
    assert_eq!(reader.event_head("missing").unwrap(), None);
    let VerifiedEventPage::Page(rows) = reader.read_verified_events("healthy", 0, 2).unwrap()
    else {
        panic!("健康流水应可读取");
    };
    assert_eq!(rows, store.read_events("healthy", 0, 2).unwrap());
    assert!(matches!(
        reader.read_verified_events("healthy", 0, usize::MAX),
        Err(VerifiedEventReadError::InvalidBounds),
    ));

    rewrite_payload(&store, r#"{"changed":true}"#);
    let VerifiedEventPage::Invalid(issue) = reader.read_verified_events("damaged", 0, 1).unwrap()
    else {
        panic!("损坏流水必须报告证据");
    };
    assert_eq!(issue, observed_issue(&store, 0));
    assert!(store.session_recovery("damaged").unwrap().is_none());
    store.quarantine_session(&issue).unwrap().unwrap();
    assert!(matches!(
        reader.read_verified_events("damaged", 0, 1).unwrap(),
        VerifiedEventPage::Blocked(record) if record.is_isolated(),
    ));
}
