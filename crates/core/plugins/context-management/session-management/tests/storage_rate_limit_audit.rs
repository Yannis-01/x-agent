//! 限流审计的资源引用必须与已认证主体一致。

use codeagent_plugin_session_management::storage::{RateLimitRejectionAudit, SqliteStore};

#[test]
fn rate_limit_audit_omits_foreign_session_and_unverified_plugin() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("agent.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    store.create_legacy_local_session("own").unwrap();
    let now = "2026-11-24T00:00:00Z";
    store
        .create_workspace("other-w", "other-user", "resources/storage", "p", now)
        .unwrap();
    store
        .create_session("other", "other-w", "c", "2027-02-24T00:00:00Z", now)
        .unwrap();
    let digest = "a".repeat(64);
    for id in ["own", "other"] {
        store
            .record_rate_limit_rejection(RateLimitRejectionAudit {
                id,
                trace_id: "trace",
                occurred_unix_seconds: 1_700_000_000,
                owner_id: "local-user",
                device_id: Some("trusted-device"),
                channel: "http",
                session_id: Some(id),
                turn_id: None,
                plugin_id: Some("unproven-plugin"),
                details_digest: &digest,
            })
            .unwrap();
    }
    let db = rusqlite::Connection::open(database).unwrap();
    let fields = |id| {
        db.query_row(
            "SELECT subject_id, device_id, session_id, plugin_id FROM audit_records WHERE audit_id=?1",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, Option<String>>(3)?)),
        ).unwrap()
    };
    assert_eq!(
        fields("own"),
        (
            "local-user".into(),
            "trusted-device".into(),
            Some("own".into()),
            None
        )
    );
    assert_eq!(
        fields("other"),
        ("local-user".into(), "trusted-device".into(), None, None)
    );
}
