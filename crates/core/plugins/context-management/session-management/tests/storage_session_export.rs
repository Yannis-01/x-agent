//! 校验导出投影的授权、内容变更检查和持久幂等接纳。

use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::{
    SessionExportAudit, SessionExportError, SessionExportQuery, SessionExportStore,
};

#[test]
fn export_commit_rechecks_owner_and_current_projection_before_recording_receipt() {
    let store = SqliteStore::open_in_memory().unwrap();
    store.create_legacy_local_session("s").unwrap();
    let scope = SessionExportQuery {
        session: "s",
        owner: "local-user",
        version: 0,
        maximum: 1024 * 1024,
    };
    let foreign = SessionExportQuery {
        owner: "other-user",
        ..scope
    };
    let key = "a".repeat(64);
    assert_eq!(
        store.begin_export(foreign, &key),
        Err(SessionExportError::NotFound)
    );
    let before = store.begin_export(scope, &key).unwrap();
    store
        .append_event(
            "accepted",
            "s",
            None,
            "TurnAccepted",
            1,
            Some(r#"{"state":"Admitted","state_version":1,"token":"private"}"#),
            "source-digest",
            None,
            "2026-11-24T00:00:00Z",
        )
        .unwrap();
    let command = "b".repeat(64);
    let zip = "c".repeat(64);
    let audit = |scope: SessionExportQuery<'static>, digest| SessionExportAudit {
        session: scope.session,
        owner: scope.owner,
        version: scope.version,
        maximum: scope.maximum,
        key_digest: &key,
        command_digest: &command,
        view_digest: digest,
        zip_digest: &zip,
    };
    assert_eq!(
        store.commit_export(audit(scope, &before)),
        Err(SessionExportError::Conflict)
    );
    assert!(!store.has_session_export(&key).unwrap());

    let current = store.read_export(scope).unwrap();
    assert_ne!(current.digest, before);
    assert_eq!(
        store.commit_export(audit(foreign, &current.digest)),
        Err(SessionExportError::NotFound)
    );
    let receipt = store.commit_export(audit(scope, &current.digest)).unwrap();
    assert_eq!(receipt.session, "s");
    assert_eq!(receipt.owner, "local-user");
    assert_eq!(receipt.zip_digest, zip);
    assert!(store.has_session_export(&key).unwrap());
    assert_eq!(
        store.begin_export(scope, &key),
        Err(SessionExportError::Conflict)
    );
    assert_eq!(
        store.commit_export(audit(scope, &current.digest)),
        Err(SessionExportError::Conflict)
    );
}
