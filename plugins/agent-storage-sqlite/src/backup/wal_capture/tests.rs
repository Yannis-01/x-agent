//! 使用真实 SQLite 写连接验证归档续接和检查点轮换。

use super::*;

const SCHEMA: &str = "v1";

#[test]
fn external_commit_after_the_base_copy_cannot_start_a_mismatched_generation() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let working = tempfile::tempdir().unwrap();
    let source = working.path().join("writer.sqlite");
    let store = SqliteStore::open(&source).unwrap();
    let first = working.path().join("first");
    let second = working.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    insert_workspace(&store, "before");
    let injected = Arc::new(AtomicBool::new(false));
    let signal = injected.clone();
    let manifest = first.join("manifest.json");
    let external = source.clone();
    let raced = store.begin_wal_generation(&first, SCHEMA, move || {
        if manifest.is_file() && !signal.swap(true, Ordering::SeqCst) {
            // 清单已写出，主 WAL 尚未截断。这条连接故意绕过服务写入协调器。
            Connection::open(&external)
                .unwrap()
                .execute_batch(
                    "CREATE TABLE external_commit (value TEXT NOT NULL);
                     INSERT INTO external_commit VALUES ('visible');",
                )
                .unwrap();
        }
        false
    });
    assert!(injected.load(Ordering::SeqCst));
    if let Ok(mut stale) = raced {
        insert_workspace(&store, "after");
        match stale.capture(&store, SCHEMA, || false) {
            Ok(_) => panic!("旧基线被误发布，截断期间的独立 DDL 无法保证被归档"),
            Err(error) => panic!("旧基线被误发布，归档回放失败: {error:?}"),
        }
    }
    assert!(matches!(raced, Err(BackupError::SourceBusy)));
    assert!(
        fs::metadata(sidecars(&source).next().unwrap())
            .unwrap()
            .len()
            > 0,
        "外部提交后的 WAL 必须保留以供重试"
    );
    let mut active = store
        .begin_wal_generation(&second, SCHEMA, || false)
        .unwrap();
    insert_workspace(&store, "after");
    let sealed = active.capture(&store, SCHEMA, || false).unwrap().unwrap();
    assert_replay(&second, &sealed, working.path(), &["after", "before"]);
    let replay = Connection::open(working.path().join("replayed-2.sqlite")).unwrap();
    let value: String = replay
        .query_row("SELECT value FROM external_commit", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, "visible");
    let unmanaged = Connection::open(&source).unwrap();
    unmanaged
        .execute("INSERT INTO external_commit VALUES ('after rotation')", [])
        .unwrap();
    assert!(matches!(
        active.capture(&store, SCHEMA, || false),
        Err(BackupError::WalSourceChanged)
    ));
}

#[test]
fn continuous_archive_replays_through_controlled_generation_rotation() {
    let working = tempfile::tempdir().unwrap();
    let source = working.path().join("main.sqlite");
    let store = SqliteStore::open(&source).unwrap();
    let first = working.path().join("first");
    let second = working.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();

    let mut active = store
        .begin_wal_generation(&first, SCHEMA, || false)
        .unwrap();
    insert_workspace(&store, "one");
    let prefix = active.capture(&store, SCHEMA, || false).unwrap().unwrap();
    assert_eq!(prefix.archive.segments.len(), 1);
    assert!(active.capture(&store, SCHEMA, || false).unwrap().is_none());

    insert_workspace(&store, "two");
    let end = active.capture(&store, SCHEMA, || false).unwrap().unwrap();
    assert_eq!(end.archive.segments.len(), 2);
    assert_eq!(
        end.archive.segments[1].first_frame,
        prefix.archive.segments[0].last_frame + 1
    );
    assert_replay(&first, &end, working.path(), &["one", "two"]);

    insert_workspace(&store, "between");
    let (mut next, sealed) = active.rotate(&store, &second, SCHEMA, || false).unwrap();
    let sealed = sealed.unwrap();
    assert_eq!(sealed.archive.segments.len(), 3);
    assert_eq!(next.base_manifest().sha256, sealed.replayed.sha256);
    assert_replay(&first, &sealed, working.path(), &["between", "one", "two"]);
    insert_workspace(&store, "three");
    let end = next.capture(&store, SCHEMA, || false).unwrap().unwrap();
    assert_eq!(end.archive.segments[0].first_frame, 1);
    assert_replay(
        &second,
        &end,
        working.path(),
        &["between", "one", "three", "two"],
    );
    assert!(matches!(
        active.capture(&store, SCHEMA, || false),
        Err(BackupError::WalSourceChanged)
    ));
}

#[test]
fn a_failed_generation_rotation_leaves_the_previous_writer_and_archive_usable() {
    let working = tempfile::tempdir().unwrap();
    let source = working.path().join("main.sqlite");
    let store = SqliteStore::open(&source).unwrap();
    let first = working.path().join("first");
    let second = working.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let mut active = store
        .begin_wal_generation(&first, SCHEMA, || false)
        .unwrap();
    insert_workspace(&store, "one");
    active.capture(&store, SCHEMA, || false).unwrap().unwrap();
    let current = fs::read(first.join("archive.json")).unwrap();

    insert_workspace(&store, "two");
    assert!(matches!(
        active.capture(&store, SCHEMA, || true),
        Err(BackupError::Cancelled)
    ));
    assert_eq!(fs::read(first.join("archive.json")).unwrap(), current);
    fs::write(second.join("database.sqlite"), b"existing backup").unwrap();
    assert!(active.rotate(&store, &second, SCHEMA, || false).is_err());
    assert!(!second.join("manifest.json").exists());

    insert_workspace(&store, "three");
    let latest = active.capture(&store, SCHEMA, || false).unwrap().unwrap();
    assert_eq!(latest.archive.segments.len(), 3);
    assert_replay(&first, &latest, working.path(), &["one", "three", "two"]);
}

#[test]
fn the_last_segment_can_be_extended_at_the_limit_if_rotation_is_unavailable() {
    let working = tempfile::tempdir().unwrap();
    let source = working.path().join("main.sqlite");
    let store = SqliteStore::open(&source).unwrap();
    let directory = working.path().join("first");
    fs::create_dir(&directory).unwrap();
    let mut active = store
        .begin_wal_generation(&directory, SCHEMA, || false)
        .unwrap();
    insert_workspace(&store, "one");
    let old = active.capture(&store, SCHEMA, || false).unwrap().unwrap();
    insert_workspace(&store, "two");

    let control = BackupControl::recoverable(SCHEMA, || false);
    let mut stage = NamedTempFile::new_in(&directory).unwrap();
    let pending = {
        let writer = store.connection.lock().unwrap();
        active
            .read_pending(&writer, &mut stage, &control, MAX_WAL_BYTES)
            .unwrap()
    };
    let latest = active
        .publish(stage, pending, &control, 1)
        .unwrap()
        .unwrap();
    assert_eq!(latest.archive.segments.len(), 1);
    assert_ne!(
        latest.archive.segments[0].sha256,
        old.archive.segments[0].sha256
    );
    assert_replay(&directory, &latest, working.path(), &["one", "two"]);
}

#[test]
fn raw_wal_over_limit_leaves_last_archive_and_can_reseed_without_claiming_continuity() {
    let working = tempfile::tempdir().unwrap();
    let source = working.path().join("main.sqlite");
    let store = SqliteStore::open(&source).unwrap();
    let older = working.path().join("older");
    let newer = working.path().join("newer");
    fs::create_dir(&older).unwrap();
    fs::create_dir(&newer).unwrap();
    let mut old = store
        .begin_wal_generation(&older, SCHEMA, || false)
        .unwrap();
    insert_workspace(&store, "old");
    let verified = old.capture(&store, SCHEMA, || false).unwrap().unwrap();

    insert_workspace(&store, "gap");
    assert!(matches!(
        old.capture_with_limit(&store, SCHEMA, || false, 32),
        Err(BackupError::WalLimitExceeded)
    ));
    let saved: WalCaptureRecord =
        serde_json::from_slice(&fs::read(older.join("archive.json")).unwrap()).unwrap();
    assert_eq!(saved, verified);
    assert_replay(&older, &saved, working.path(), &["old"]);

    // 新基线来自 SQLite 当前的独立校验视图。
    let mut replacement = store
        .begin_wal_generation(&newer, SCHEMA, || false)
        .unwrap();
    assert_ne!(replacement.base_manifest().sha256, saved.replayed.sha256);
    insert_workspace(&store, "new");
    let latest = replacement
        .capture(&store, SCHEMA, || false)
        .unwrap()
        .unwrap();
    assert_eq!(latest.archive.segments[0].first_frame, 1);
    assert_replay(&newer, &latest, working.path(), &["gap", "new", "old"]);
}

#[test]
fn a_busy_checkpoint_restores_the_old_generation_marker() {
    let working = tempfile::tempdir().unwrap();
    let source = working.path().join("main.sqlite");
    let store = SqliteStore::open(&source).unwrap();
    let older = working.path().join("older");
    let newer = working.path().join("newer");
    fs::create_dir(&older).unwrap();
    fs::create_dir(&newer).unwrap();
    let mut old = store
        .begin_wal_generation(&older, SCHEMA, || false)
        .unwrap();
    insert_workspace(&store, "one");
    old.capture(&store, SCHEMA, || false).unwrap().unwrap();
    let mut reader = Connection::open(&source).unwrap();
    let pinned = reader.transaction().unwrap();
    let visible: i64 = pinned
        .query_row("SELECT count(*) FROM workspaces", [], |row| row.get(0))
        .unwrap();
    assert_eq!(visible, 1);
    insert_workspace(&store, "two");
    store
        .connection
        .lock()
        .unwrap()
        .busy_timeout(std::time::Duration::from_millis(10))
        .unwrap();

    assert!(matches!(
        old.rotate(&store, &newer, SCHEMA, || false),
        Err(BackupError::SourceBusy)
    ));
    let writer = store.connection.lock().unwrap();
    assert_eq!(
        super::writer::current_generation(&writer).unwrap(),
        old.generation
    );
    let autocheckpoint: i64 = writer
        .pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))
        .unwrap();
    assert_eq!(autocheckpoint, 0);
    drop(writer);
    pinned.rollback().unwrap();
    insert_workspace(&store, "three");
    let latest = old.capture(&store, SCHEMA, || false).unwrap().unwrap();
    assert_replay(&older, &latest, working.path(), &["one", "three", "two"]);
}

fn insert_workspace(store: &SqliteStore, workspace: &str) {
    store
        .create_workspace(
            workspace,
            "local-user",
            workspace,
            "policy",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
}

fn assert_replay(
    directory: &Path,
    generation: &WalCaptureRecord,
    working: &Path,
    expected: &[&str],
) {
    let output = working.join(format!("replayed-{}.sqlite", expected.len()));
    SqliteStore::replay_wal_archive(
        directory.join("database.sqlite"),
        &generation.base,
        &generation.archive,
        &generation
            .archive
            .segments
            .iter()
            .map(|segment| directory.join(format!("{}.wal", segment.sha256)))
            .collect::<Vec<_>>(),
        &output,
        SCHEMA,
        || false,
    )
    .unwrap();
    let database = Connection::open(output).unwrap();
    let mut statement = database
        .prepare("SELECT workspace_id FROM workspaces ORDER BY workspace_id")
        .unwrap();
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(ids, expected);
}
