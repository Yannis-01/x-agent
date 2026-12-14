//! 核对生产打开入口的迁移历史和旧数据库兼容性。

use agent_model_selection_storage::sqlite::write_turn_model_binding;
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::ModelRef;
use futures_core::future::BoxFuture;
use model_access_contracts::SessionSelectionSource;
use rusqlite::Connection;
use sqlx_core::{
    connection::{ConnectOptions, Connection as _},
    error::BoxDynError,
    migrate::{Migration, MigrationSource, MigrationType, Migrator},
};
use sqlx_sqlite::SqliteConnectOptions;
use std::path::Path;

include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

#[test]
fn embedded_scripts_match_the_migration_directory() {
    // 编译期嵌入的脚本必须与迁移目录一一对应；沿用另一个检出生成的缓存文件时，这里先失败。
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../../migrations");
    let mut on_disk: Vec<(i64, String, String)> = std::fs::read_dir(directory)
        .expect("read migrations directory")
        .map(|entry| {
            let path = entry.expect("read migration directory entry").path();
            read_migration(&path).expect("every directory entry is a readable SQL migration")
        })
        .collect();
    on_disk.sort();
    let mut embedded: Vec<(i64, String, String)> = SQL_FILES
        .iter()
        .map(|&(version, _, filename, sql)| (version, filename.to_owned(), sql.to_owned()))
        .collect();
    embedded.sort();
    let names = |scripts: &[(i64, String, String)]| -> Vec<(i64, String)> {
        scripts
            .iter()
            .map(|(version, filename, _)| (*version, filename.clone()))
            .collect()
    };
    assert_eq!(
        names(&embedded),
        names(&on_disk),
        "嵌入的迁移脚本清单与迁移目录不一致"
    );
    for ((_, _, embedded_sql), (version, filename, disk_sql)) in embedded.iter().zip(&on_disk) {
        assert!(
            embedded_sql == disk_sql,
            "嵌入的迁移脚本内容与文件不一致：{version}_{filename}"
        );
    }
}

/// 读一个迁移文件：版本号取自文件名的前缀，其余部分是脚本在 `SQL_FILES` 里登记的名字。
fn read_migration(path: &Path) -> Option<(i64, String, String)> {
    if !path.is_file() || path.extension().is_none_or(|extension| extension != "sql") {
        return None;
    }
    let (prefix, filename) = path
        .file_name()
        .and_then(|name| name.to_str())?
        .split_once('_')?;
    let sql = std::fs::read_to_string(path).ok()?;
    Some((prefix.parse().ok()?, filename.to_owned(), sql))
}

#[derive(Debug)]
struct MigrationsThrough {
    version: i64,
    legacy_model_numbers: bool,
}

impl MigrationSource<'static> for MigrationsThrough {
    fn resolve(self) -> BoxFuture<'static, Result<Vec<Migration>, BoxDynError>> {
        Box::pin(async move {
            Ok(SQL_FILES
                .iter()
                .filter_map(|&(version, description, filename, sql)| {
                    let version = if self.legacy_model_numbers && version >= 37 {
                        if version == 37 {
                            return None;
                        }
                        version - 1
                    } else {
                        version
                    };
                    (version <= self.version).then(|| {
                        Migration::new(
                            version,
                            description.into(),
                            MigrationType::from_filename(filename),
                            sql.into(),
                            sql.starts_with("-- no-transaction"),
                        )
                    })
                })
                .collect())
        })
    }
}

fn migrate_through(path: &Path, version: i64) {
    migrate_fixture(path, version, false);
}

fn migrate_fixture(path: &Path, version: i64, legacy_model_numbers: bool) {
    futures_executor::block_on(async {
        let migrator = Migrator::new(MigrationsThrough {
            version,
            legacy_model_numbers,
        })
        .await
        .unwrap();
        let mut connection = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .connect()
            .await
            .unwrap();
        migrator.run(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    });
}

fn migration_tail(db: &Connection) -> Vec<(i64, String, Vec<u8>, String)> {
    db.prepare(
        "SELECT version, description, checksum, installed_on
         FROM _sqlx_migrations WHERE version >= 37 ORDER BY version",
    )
    .unwrap()
    .query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[test]
fn session_model_tables_are_retired() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("models.sqlite");
    migrate_through(&path, 43);
    let old = Connection::open(&path).unwrap();
    old.execute_batch("INSERT INTO workspaces VALUES ('old-workspace','owner','/root','policy','2026-01-01','2026-01-01');
        INSERT INTO sessions(session_id,workspace_id,state,state_version,config_snapshot_id,retention_until,created_at,updated_at)
        VALUES ('old','old-workspace','Active',0,'cfg','2099','2026','2026');
        INSERT INTO session_model_selections(session_id,provider_id,model_id,revision) VALUES ('old','first','pinned',7);").unwrap();
    drop(old);
    drop(SqliteStore::open(&path).unwrap());
    let db = Connection::open(&path).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table'
        AND name IN ('session_model_selections','transcript_session_model_selections')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    let saved = agent_model_selection_storage::sqlite::read_selection(&db, "old")
        .unwrap()
        .unwrap();
    assert_eq!(saved.model.provider_id.as_deref(), Some("first"));
    assert_eq!(saved.model.model_id, "pinned");
    assert_eq!(saved.revision, 7);
}

#[test]
fn upgrades_legacy_model_migrations_and_preserves_saved_selections() {
    for legacy_version in [37, 42] {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("legacy-model.sqlite");
        migrate_fixture(&path, legacy_version, true);
        let db = Connection::open(&path).unwrap();
        db.execute(
            "INSERT INTO transcript_session_model_selections
             (session_id, session_created_at_ms, provider_id, model_id)
             VALUES ('session', 123, 'provider', 'model')",
            [],
        )
        .unwrap();
        let expected_name = (legacy_version == 42).then_some("Display name");
        if let Some(name) = expected_name {
            db.execute(
                "UPDATE transcript_session_model_selections SET model_name = ?1",
                [name],
            )
            .unwrap();
        }
        let old_tail = migration_tail(&db);
        assert!(SqliteStore::needs_startup_migration_backup(&path).unwrap());
        assert_eq!(migration_tail(&db), old_tail);
        drop(db);
        drop(SqliteStore::open(&path).unwrap());
        assert!(!SqliteStore::needs_startup_migration_backup(&path).unwrap());
        drop(SqliteStore::open(&path).unwrap());

        let db = Connection::open(&path).unwrap();
        let tail = migration_tail(&db);
        assert_eq!(&tail[0].1, "question requests");
        for (index, (version, description, checksum, installed_on)) in old_tail.iter().enumerate() {
            assert_eq!(
                &tail[index + 1],
                &(
                    *version + 1,
                    description.clone(),
                    checksum.clone(),
                    installed_on.clone()
                ),
            );
        }
        let mismatched: i64 = db
            .query_row(
                "SELECT count(*) FROM _sqlx_migrations m
                 LEFT JOIN schema_migrations s ON s.version = printf('%03d', m.version)
                 WHERE s.checksum IS NOT lower(hex(m.checksum))",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(mismatched, 0);
        let saved: (String, i64, String, String, Option<String>) = db
            .query_row(
                "SELECT session_id, session_created_at_ms, json_extract(value, '$.provider_id'),
                        json_extract(value, '$.model_id'), json_extract(value, '$.model_name')
                 FROM pending_session_meta_imports WHERE plugin_name='model_selection' AND name='current_model'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            saved,
            (
                "session".into(),
                123,
                "provider".into(),
                "model".into(),
                expected_name.map(str::to_owned)
            ),
        );
    }
}

#[test]
fn rejects_unknown_checksums_in_a_legacy_model_history() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().join("unknown-model-history.sqlite");
    migrate_fixture(&path, 42, true);
    let db = Connection::open(&path).unwrap();
    db.execute(
        "UPDATE _sqlx_migrations SET checksum = X'01' WHERE version = 38",
        [],
    )
    .unwrap();
    let before = migration_tail(&db);

    assert!(SqliteStore::needs_startup_migration_backup(&path).is_err());
    assert!(SqliteStore::open(&path).is_err());
    assert_eq!(migration_tail(&db), before);
}

#[test]
fn failed_question_migration_rolls_back_renumbering() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().join("model-history-rollback.sqlite");
    migrate_fixture(&path, 42, true);
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER deny_question_migration BEFORE INSERT ON _sqlx_migrations
         WHEN NEW.version = 37 BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
    )
    .unwrap();
    let before = migration_tail(&db);

    assert!(SqliteStore::open(&path).is_err());
    assert_eq!(migration_tail(&db), before);
    let question_table: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'question_requests')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!question_table);
}

#[test]
fn selection_revision_upgrades_existing_sse_migration_history() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("database.sqlite");
    migrate_through(&db, 35);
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
fn turn_binding_merge_preserves_exact_models_and_provider_only_rows() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("turn-bindings.sqlite");
    migrate_through(&db, 41);
    let connection = Connection::open(&db).unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO workspaces VALUES ('workspace', 'owner', '.', 'policy', 'now', 'now');
             INSERT INTO sessions(session_id, workspace_id, state, state_version, config_snapshot_id,
                                  retention_until, created_at, updated_at)
                 VALUES ('session', 'workspace', 'Active', 1, 'config', 'later', 'now', 'now');
             INSERT INTO session_branches(branch_id, session_id, fork_event_id,
                                          config_snapshot_id, plugin_versions_json, created_at)
                 VALUES ('branch', 'session', 'event', 'config', '{}', 'now');
             INSERT INTO turns(turn_id, session_id, branch_id, state, state_version, input_message_id,
                               config_snapshot_id, plugin_versions_json, secret_reference_versions_json,
                               budget_snapshot_json, created_at, updated_at)
                 SELECT id, 'session', 'branch', 'Running', 1, 'message',
                        'config', '{}', '{}', '{}', 'now', 'now'
                 FROM (SELECT 'with-model' AS id UNION ALL SELECT 'provider-only');
             INSERT INTO turn_text_provider_bindings(turn_id, plugin_id, plugin_version, config_digest)
                 SELECT turn_id, 'plugin', '1', printf('%064d', 0) FROM turns;
             INSERT INTO turn_model_bindings(turn_id, provider_id, model_id, model_name,
                                             selection_revision, selection_source)
                 VALUES ('with-model', 'provider', 'model', 'Display name', 2, 'session');",
        )
        .unwrap();
    drop(connection);

    let store = SqliteStore::open(&db).unwrap();
    store.validate_critical_schema().unwrap();
    let exact = store
        .load_turn_provider_config("with-model", "session", 1)
        .unwrap()
        .unwrap();
    let model = exact.model.unwrap();
    assert_eq!(model.provider_id.as_deref(), Some("provider"));
    assert_eq!(model.model_id, "model");
    let legacy = store
        .load_turn_provider_config("provider-only", "session", 1)
        .unwrap()
        .unwrap();
    assert!(legacy.model.is_none());
    assert_eq!(legacy.config_digest, exact.config_digest);
    drop(store);

    let connection = Connection::open(&db).unwrap();
    let details: (String, i64, String) = connection
        .query_row(
            "SELECT model_name, selection_revision, selection_source
             FROM turn_text_provider_bindings WHERE turn_id = 'with-model'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(details, ("Display name".into(), 2, "session".into()));
    let new_model = ModelRef {
        provider_id: Some("provider".into()),
        model_id: "new-model".into(),
    };
    assert!(
        write_turn_model_binding(
            &connection,
            "provider-only",
            &new_model,
            None,
            "sdk_override",
            None,
        )
        .unwrap()
    );
    assert!(
        !write_turn_model_binding(
            &connection,
            "provider-only",
            &model,
            Some(2),
            "session",
            Some("Display name"),
        )
        .unwrap()
    );
    let new_details: (String, Option<String>) = connection
        .query_row(
            "SELECT model_id, model_name FROM turn_text_provider_bindings WHERE turn_id = 'provider-only'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(new_details, ("new-model".into(), None));
    let old_table: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'turn_model_bindings')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!old_table);

    connection
        .execute_batch("PRAGMA foreign_keys = ON; DELETE FROM turns WHERE turn_id = 'with-model';")
        .unwrap();
    let remaining: i64 = connection
        .query_row(
            "SELECT count(*) FROM turn_text_provider_bindings",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 1);
}

#[test]
fn manual_model_switch_records_before_and_after_display_names() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("switch-history.sqlite");
    let store = SqliteStore::open(&db).unwrap();
    let now = "2026-12-05T00:00:00Z";
    store
        .create_workspace("workspace", "owner", ".", "policy", now)
        .unwrap();
    store
        .create_session("session", "workspace", "config", now, now)
        .unwrap();
    let scope = TurnAdmissionScope::Owner("owner");
    let first = ModelRef {
        provider_id: Some("first".into()),
        model_id: "shared-id".into(),
    };
    let second = ModelRef {
        provider_id: Some("second".into()),
        model_id: "shared-id".into(),
    };
    let unnamed = ModelRef {
        provider_id: Some("second".into()),
        model_id: "unnamed".into(),
    };
    let name = |model: &ModelRef| {
        if model == &first {
            Some("First display name".into())
        } else if model == &second {
            Some("Second display name".into())
        } else {
            None
        }
    };
    store
        .write_session_with_names(
            "session",
            scope,
            &second,
            Some(&first),
            SessionSelectionSource::Manual,
            &name,
        )
        .unwrap();
    store
        .write_session_with_names(
            "session",
            scope,
            &unnamed,
            Some(&first),
            SessionSelectionSource::Manual,
            &name,
        )
        .unwrap();

    let connection = Connection::open(&db).unwrap();
    let mut query = connection
        .prepare(
            "SELECT h.from_model_name, h.to_model_name, json_extract(e.payload_json, '$.model')
         FROM session_model_switch_history h JOIN events e USING (event_id)
         WHERE e.session_id = 'session' AND e.event_type = 'ModelSwitched'
         ORDER BY e.sequence",
        )
        .unwrap();
    let rows: Vec<(Option<String>, Option<String>, String)> = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                Some("First display name".into()),
                Some("Second display name".into()),
                "shared-id".into()
            ),
            (Some("Second display name".into()), None, "unnamed".into()),
        ],
    );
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
