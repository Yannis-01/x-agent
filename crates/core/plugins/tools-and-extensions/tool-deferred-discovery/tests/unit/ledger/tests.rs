use super::*;
use core_contracts::SessionId;

#[test]
fn register_reports_new_names_once_and_scopes_them_to_the_session() {
    let ledger = DiscoveryLedger::new();
    let a = SessionId::new("a");
    let b = SessionId::new("b");
    assert_eq!(ledger.register(&a, ["One".to_owned()]), ["One"]);
    assert!(ledger.register(&a, ["One".to_owned()]).is_empty());
    assert!(ledger.contains(&a, "One"));
    assert!(!ledger.contains(&b, "One"));
    assert_eq!(
        ledger.register(&a, ["Two".to_owned(), "One".to_owned()]),
        ["Two"]
    );
    assert_eq!(
        ledger.discovered(&a),
        BTreeSet::from(["One".to_owned(), "Two".to_owned()])
    );
    assert_eq!(ledger.len(), 1);
}

#[test]
fn forget_drops_only_the_named_session() {
    let ledger = DiscoveryLedger::new();
    let a = SessionId::new("a");
    let b = SessionId::new("b");
    ledger.register(&a, ["One".to_owned()]);
    ledger.register(&b, ["Two".to_owned()]);
    ledger.forget(&a);
    assert!(!ledger.contains(&a, "One"));
    assert!(ledger.contains(&b, "Two"));
    assert_eq!(ledger.len(), 1);
}
