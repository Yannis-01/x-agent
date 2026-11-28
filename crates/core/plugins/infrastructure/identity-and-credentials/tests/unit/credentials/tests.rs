use super::*;
use codeagent_plugin_session_management::storage::SqliteStore;

#[test]
fn verification_rejects_before_issuance_and_at_exact_expiry_without_sleeping() {
    let store = SqliteStore::open_in_memory().unwrap();
    let credentials = CredentialManager::new(store.clone()).unwrap();
    assert!(
        store
            .register_device_identity("d", "owner", "keychain:d", 10)
            .unwrap()
    );
    let token = credentials
        .issue_at("d", &[TokenScope::Read], Duration::from_secs(10), 20)
        .unwrap();
    for (now, expected) in [
        (19, false),
        (20, true),
        (29, true),
        (30, false),
        (31, false),
    ] {
        let found = credentials
            .authenticate_at(token.expose_secret(), TokenScope::Read, now)
            .unwrap();
        assert_eq!(found.is_some(), expected, "verification time {now}");
    }
}
