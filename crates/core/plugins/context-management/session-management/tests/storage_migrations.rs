//! 核对生产打开入口的迁移历史和旧数据库兼容性。

use codeagent_plugin_session_management::storage::SqliteStore;
use rusqlite::Connection;

#[test]
fn selection_revision_upgrades_existing_sse_migration_history() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("database.sqlite");
    drop(SqliteStore::open(&db).unwrap());
    let connection = Connection::open(&db).unwrap();
    let sse_history = |db: &Connection| -> Vec<(i64, Vec<u8>)> {
        db.prepare("SELECT version, checksum FROM _sqlx_migrations WHERE version BETWEEN 33 AND 35 ORDER BY version")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let original = sse_history(&connection);
    assert_eq!(original.len(), 3);
    connection
        .execute_batch(
            "DROP TABLE session_model_switch_history;
         ALTER TABLE session_model_selections DROP COLUMN revision;
         ALTER TABLE turn_admission_receipts DROP COLUMN requested_model_json;
         ALTER TABLE turn_model_bindings DROP COLUMN selection_revision;
         ALTER TABLE turn_model_bindings DROP COLUMN selection_source;
         DELETE FROM _sqlx_migrations WHERE version = 36;
         DELETE FROM schema_migrations WHERE version = '036';",
        )
        .unwrap();
    drop(connection);

    drop(SqliteStore::open(&db).unwrap());
    let connection = Connection::open(&db).unwrap();
    assert_eq!(sse_history(&connection), original);
    let selection_revision_applied: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 36 AND success = 1)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(selection_revision_applied);
}

#[test]
fn sqlx_runs_numbered_scripts_and_keeps_legacy_indexes() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("database.sqlite");
    drop(SqliteStore::open(&db).unwrap());
    let connection = Connection::open(&db).unwrap();
    let applied: i64 = connection
        .query_row(
            "SELECT count(*) FROM _sqlx_migrations WHERE version BETWEEN 1 AND 31
                AND success = 1 AND length(checksum) = 48",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(applied, 31);
    let registered: i64 = connection
        .query_row(
            "SELECT count(*) FROM schema_migrations WHERE length(checksum) = 96",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(registered >= applied);
    let indexes: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'index'
             AND name IN ('idx_sessions_workspace_state', 'idx_turns_session_state',
                          'idx_events_session_type', 'idx_event_cursors_session_sequence')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexes, 4);
}

#[test]
fn opening_an_older_rusqlite_database_adopts_schema_without_losing_rows() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("legacy.sqlite");
    let legacy = Connection::open(&db).unwrap();
    legacy
        .execute_batch(include_str!(
            "../../../../../../migrations/001_workspaces_devices.sql"
        ))
        .unwrap();
    legacy
        .execute_batch(
            "INSERT INTO workspaces VALUES ('existing', 'owner', '/workspace', 'policy',
             '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');",
        )
        .unwrap();
    drop(legacy);

    drop(SqliteStore::open(&db).unwrap());
    let connection = Connection::open(&db).unwrap();
    let owner: String = connection
        .query_row(
            "SELECT owner_id FROM workspaces WHERE workspace_id = 'existing'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(owner, "owner");
    let integrated: i64 = connection
        .query_row(
            "SELECT count(*) FROM _sqlx_migrations WHERE version = 1 AND success = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(integrated, 1);
}

#[test]
fn a_changed_applied_checksum_is_a_recoverable_startup_failure() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("database.sqlite");
    drop(SqliteStore::open(&db).unwrap());
    let connection = Connection::open(&db).unwrap();
    connection
        .execute(
            "UPDATE _sqlx_migrations SET checksum = X'01' WHERE version = 2",
            [],
        )
        .unwrap();
    drop(connection);

    let error = SqliteStore::open(&db).err().expect("校验不应放行");
    assert!(error.is_recoverable_open_failure());
}

#[test]
fn failed_script_rolls_back_earlier_pending_scripts_and_their_history() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("rollback.sqlite");
    drop(SqliteStore::open(&db).unwrap());
    let raw = Connection::open(&db).unwrap();
    raw.execute_batch(
        "DELETE FROM _sqlx_migrations WHERE version >= 12;
         DROP TABLE turn_text_provider_bindings;
         CREATE TRIGGER deny_migration BEFORE INSERT ON _sqlx_migrations
         WHEN NEW.version = 13 BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
    )
    .unwrap();
    drop(raw);

    assert!(
        SqliteStore::open(&db)
            .err()
            .unwrap()
            .is_recoverable_open_failure()
    );
    let raw = Connection::open(&db).unwrap();
    let remains: i64 = raw
        .query_row(
            "SELECT (SELECT count(*) FROM _sqlx_migrations WHERE version >= 12)
                  + (SELECT count(*) FROM sqlite_schema WHERE name = 'turn_text_provider_bindings')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remains, 0);
}

#[test]
fn session_event_high_water_is_backfilled_on_upgrade_and_survives_tail_loss() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before-session-recovery.sqlite");
    let time = "2026-11-20T00:00:00Z";
    {
        let store = SqliteStore::open(&path).unwrap();
        store.create_workspace("w", "u", ".", "p", time).unwrap();
        for id in ["with-events", "empty"] {
            store.create_session(id, "w", "c", time, time).unwrap();
        }
        for id in ["before", "at-upgrade"] {
            store
                .append_event(
                    id,
                    "with-events",
                    None,
                    "LegacyEvent",
                    1,
                    Some("{}"),
                    id,
                    None,
                    time,
                )
                .unwrap();
        }
    }
    {
        let raw = Connection::open(&path).unwrap();
        raw.execute_batch(
            "DROP TRIGGER track_committed_session_event;
             DROP TABLE session_event_heads;
             DROP TABLE session_recovery;
             DELETE FROM _sqlx_migrations WHERE version=27;
             DELETE FROM schema_migrations WHERE version='027';",
        )
        .unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.event_head("empty").unwrap(), Some(0));
    assert_eq!(store.event_head("with-events").unwrap(), Some(2));
    let raw = Connection::open(&path).unwrap();
    raw.execute("DELETE FROM events WHERE event_id='at-upgrade'", [])
        .unwrap();
    assert_eq!(store.event_head("with-events").unwrap(), Some(2));
    let result = store.synchronize_session_recovery("v1").unwrap();
    assert_eq!(result.issues[0].sequence, Some(2));
    assert!(
        store
            .session_recovery("with-events")
            .unwrap()
            .unwrap()
            .is_isolated()
    );
}
