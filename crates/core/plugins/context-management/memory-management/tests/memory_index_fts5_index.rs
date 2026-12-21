//! SDV for FTS5 memory index behavior.
use std::{collections::HashSet, fs, path::Path};

use codeagent_plugin_memory_management::memory_index_fts5::{
    Fts5Index, ReconcileStats, tokenize_for_indexing, tokenize_fts5_query,
};
use context_management_contracts::memory::{FindRelevantMemoriesOptions, MemoryError, MemoryIndex};
use tempfile::TempDir;

fn write_memory(dir: &Path, filename: &str, frontmatter: &str, body: &str) {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, format!("---\n{frontmatter}\n---\n{body}\n")).unwrap();
}

fn index_dir(memory: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    write_memory(
        dir.path(),
        "rust.md",
        "type: project\ndescription: Rust memory guide\nlayer: dynamic",
        "Rust memory 内存管理 and sqlite fts5 search",
    );
    let _ = memory;
    dir
}

fn query(index: &Fts5Index, memory_dir: &Path, q: &str) -> Vec<String> {
    let opts = FindRelevantMemoriesOptions::default();
    index
        .find_relevant(q, memory_dir.to_str().unwrap(), &opts)
        .unwrap()
        .into_iter()
        .map(|hit| hit.path)
        .collect()
}

/// SDV for tokenization asymmetry.
/// # Brief
/// Index tokens keep ASCII words and CJK bigrams; query tokens drop question and stop words.
#[test]
fn sdv_tokenizer_index_and_query_sides() {
    let indexed = tokenize_for_indexing("Rust内存管理 setup 2025");
    assert_eq!(
        indexed,
        vec!["rust", "内存", "存管", "管理", "setup", "2025"]
    );
    let query_tokens = tokenize_fts5_query("为什么 Rust 内存 怎么管理 the 一个");
    assert_eq!(query_tokens, vec!["rust", "内存", "管理"]);
}

/// SDV for missing-index self healing and schema creation.
/// # Brief
/// First query creates the database and returns empty; second query recalls the memory.
#[test]
fn sdv_missing_index_rebuilds_and_self_heals() {
    let dir = index_dir("rust");
    let index = Fts5Index::new();
    let first = query(&index, dir.path(), "rust");
    assert!(first.is_empty());
    let db = dir.path().join("_memory_index.sqlite");
    assert!(db.is_file());
    let conn = rusqlite::Connection::open(&db).unwrap();
    let mut columns = conn
        .prepare("PRAGMA table_info(memory_index)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    columns.sort();
    assert!(columns.contains(&"content".to_string()));
    assert!(columns.contains(&"layer".to_string()));
    assert!(columns.contains(&"original_description".to_string()));
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type IN ('table','view')")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(tables.iter().any(|name| name == "memory_index"));
    assert!(tables.iter().any(|name| name == "memory_vocab"));
    assert!(tables.iter().any(|name| name == "memory_file_mtime"));
    drop(conn);
    let second = query(&index, dir.path(), "rust");
    assert_eq!(second, vec![dir.path().join("rust.md").to_string_lossy()]);
}

/// SDV for old-schema detection and rebuild.
/// # Brief
/// A database missing content/layer columns is dropped, rebuilt and returns empty on that call.
#[test]
fn sdv_old_schema_is_rebuilt_once() {
    let dir = index_dir("old");
    let db = dir.path().join("_memory_index.sqlite");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE VIRTUAL TABLE memory_index USING fts5(description, filename UNINDEXED, type UNINDEXED, filepath UNINDEXED);",
    )
    .unwrap();
    drop(conn);
    let index = Fts5Index::new();
    assert!(query(&index, dir.path(), "rust").is_empty());
    let conn = rusqlite::Connection::open(&db).unwrap();
    let mut columns = conn
        .prepare("PRAGMA table_info(memory_index)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    columns.sort();
    assert!(columns.contains(&"content".to_string()));
    assert!(columns.contains(&"layer".to_string()));
    assert_eq!(
        query(&index, dir.path(), "rust"),
        vec![dir.path().join("rust.md").to_string_lossy()]
    );
}

/// SDV for experience type exclusion across index paths.
/// # Brief
/// Experience files are never inserted, reconciled or rebuilt into the FTS5 table.
#[test]
fn sdv_experience_files_are_skipped_in_all_paths() {
    let dir = index_dir("experience");
    write_memory(
        dir.path(),
        "experience_one.md",
        "type: experience\ndescription: Rust experience\nlayer: dynamic",
        "Rust memory 内存管理 experience",
    );
    let index = Fts5Index::new();
    assert!(query(&index, dir.path(), "rust").is_empty());
    let conn = rusqlite::Connection::open(dir.path().join("_memory_index.sqlite")).unwrap();
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM memory_index", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    let experience: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM memory_index WHERE filename = 'experience_one.md'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(experience, 0);
}

/// SDV for P0/P1/P2 filters and ranking.
/// # Brief
/// Covers common-term IDF drop, CJK hit weight threshold, persistent/type exclusion,
/// already surfaced paths and the limit of five results.
#[test]
fn sdv_filters_and_limit_follow_design() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..12_usize {
        write_memory(
            dir.path(),
            &format!("common_{i}.md"),
            "type: project\ndescription: rust common\nlayer: dynamic",
            "rust rust rust",
        );
    }
    let index = Fts5Index::new();
    // First query builds the index; common term df/N > 0.3 when N >= 10.
    assert!(query(&index, dir.path(), "rust").is_empty());
    let next = query(&index, dir.path(), "rust");
    assert!(next.is_empty());

    let small = tempfile::tempdir().unwrap();
    for i in 0..7_usize {
        write_memory(
            small.path(),
            &format!("hit_{i}.md"),
            "type: project\ndescription: rust guide\nlayer: dynamic",
            "rust memory",
        );
    }
    write_memory(
        small.path(),
        "persistent.md",
        "type: feedback\ndescription: rust persistent\nlayer: persistent",
        "rust memory",
    );
    write_memory(
        small.path(),
        "user.md",
        "type: user\ndescription: rust user",
        "rust memory",
    );
    // First call builds the index and returns empty for this round.
    assert!(query(&index, small.path(), "rust").is_empty());
    let persistent_filter = FindRelevantMemoriesOptions {
        exclude_types: HashSet::from(["persistent".to_string()]),
        ..FindRelevantMemoriesOptions::default()
    };
    let hits: Vec<String> = index
        .find_relevant("rust", small.path().to_str().unwrap(), &persistent_filter)
        .unwrap()
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    assert_eq!(hits.len(), 5);
    assert!(!hits.iter().any(|path| path.ends_with("persistent.md")));
    assert!(!hits.iter().any(|path| path.ends_with("user.md")));

    let opts = FindRelevantMemoriesOptions {
        already_surfaced: HashSet::from([hits[0].clone()]),
        exclude_types: HashSet::from(["persistent".to_string()]),
        ..FindRelevantMemoriesOptions::default()
    };
    let filtered = index
        .find_relevant("rust", small.path().to_str().unwrap(), &opts)
        .unwrap();
    assert!(!filtered.iter().any(|hit| hit.path == hits[0]));

    let no_filter = FindRelevantMemoriesOptions {
        exclude_types: std::collections::HashSet::new(),
        ..FindRelevantMemoriesOptions::default()
    };
    let unfiltered = index
        .find_relevant("persistent", small.path().to_str().unwrap(), &no_filter)
        .unwrap();
    assert!(
        unfiltered
            .iter()
            .any(|hit| hit.path.ends_with("persistent.md"))
    );

    let cjk = tempfile::tempdir().unwrap();
    write_memory(
        cjk.path(),
        "cjk.md",
        "type: project\ndescription: 内存\nlayer: dynamic",
        "内存",
    );
    assert!(query(&index, cjk.path(), "内存").is_empty());
    assert_eq!(query(&index, cjk.path(), "内存"), Vec::<String>::new());
}

/// SDV for reconcile, side table cleanup and force rebuild.
/// # Brief
/// New files are picked up after directory change; deletions remove rows and side table rows;
/// force rebuild recreates database; timeout refuses destructive rebuild.
#[test]
fn sdv_reconcile_side_table_force_rebuild_and_timeout() {
    let dir = index_dir("rust");
    let index = Fts5Index::new();
    assert!(query(&index, dir.path(), "rust").is_empty());
    assert_eq!(query(&index, dir.path(), "rust").len(), 1);
    write_memory(
        dir.path(),
        "new.md",
        "type: project\ndescription: rust new\nlayer: dynamic",
        "rust memory new",
    );
    // A newly created file changes the directory mtime.
    let stats: ReconcileStats = index.reconcile_index(dir.path().to_str().unwrap()).unwrap();
    assert!(stats.added >= 1);
    let hits = query(&index, dir.path(), "rust");
    assert!(hits.iter().any(|path| path.ends_with("new.md")));

    fs::remove_file(dir.path().join("new.md")).unwrap();
    let stats = index.reconcile_index(dir.path().to_str().unwrap()).unwrap();
    assert!(stats.removed >= 1);
    let conn = rusqlite::Connection::open(dir.path().join("_memory_index.sqlite")).unwrap();
    let mtime_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM memory_file_mtime WHERE filename = 'new.md'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mtime_count, 0);
    drop(conn);

    write_memory(
        dir.path(),
        "rust.md",
        "type: project\ndescription: Rust rebuilt guide\nlayer: dynamic",
        "Rust rebuilt content",
    );
    let rebuilt = index
        .force_rebuild_index(dir.path().to_str().unwrap())
        .unwrap();
    assert_eq!(rebuilt, 1);
    assert_eq!(query(&index, dir.path(), "rebuilt").len(), 1);

    let before = query(&index, dir.path(), "rebuilt");
    let timeout_index = Fts5Index::with_scan_timeout_ms(0);
    assert!(matches!(
        timeout_index.rebuild_index(dir.path().to_str().unwrap()),
        Err(MemoryError::ScanTimeout)
    ));
    assert_eq!(query(&index, dir.path(), "rebuilt"), before);
}

/// SDV for event-driven insert/delete and plugin lifecycle.
/// # Brief
/// Mounting the plugin registers FTS5 into memory-index; write/delete events sync immediately;
/// disposal unregisters the implementation.
#[tokio::test]
async fn sdv_plugin_syncs_events_and_unregisters_on_dispose() {
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use codeagent_plugin_memory_management::memory_index::MemoryIndexPlugin;
    use codeagent_plugin_memory_management::memory_index_fts5::MemoryIndexFts5Plugin;
    use context_management_contracts::memory::{
        MemoryDeleteEvent, MemoryDeletePayload, MemoryIndexService, MemoryWriteEvent,
        MemoryWritePayload,
    };
    use cordis_plugin_sdk::Runtime;

    let dir = index_dir("events");
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fs_fiber = context
        .plugin(FileSystemPlugin, FileSystemConfig::new(dir.path()))
        .await
        .unwrap();
    let index_fiber = context.plugin(MemoryIndexPlugin, ()).await.unwrap();
    let fts_fiber = context.plugin(MemoryIndexFts5Plugin, ()).await.unwrap();
    let service = context.get::<MemoryIndexService>().unwrap();
    // Writing a memory file and emitting memory-management/memory.write makes it searchable immediately.
    write_memory(
        dir.path(),
        "event.md",
        "type: project\ndescription: Event rust memory\nlayer: dynamic",
        "event rust content",
    );
    context
        .emit::<MemoryWriteEvent>(
            codeagent_plugin_memory_management::event_envelope::envelope_for::<MemoryWriteEvent, _>(
                MemoryWritePayload {
                    memory_dir: dir.path().to_string_lossy().into_owned(),
                    filename: "event.md".into(),
                    memory_type: "project".into(),
                },
            ),
        )
        .unwrap();
    let opts = FindRelevantMemoriesOptions::default();
    let hits = service
        .call(|svc, _| svc.find_relevant("event", dir.path().to_str().unwrap(), &opts))
        .unwrap()
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("event.md"));

    context
        .emit::<MemoryDeleteEvent>(codeagent_plugin_memory_management::event_envelope::envelope_for::<MemoryDeleteEvent, _>(MemoryDeletePayload {
            memory_dir: dir.path().to_string_lossy().into_owned(),
            filename: "event.md".into(),
            reason: "test".into(),
        }))
        .unwrap();
    fs::remove_file(dir.path().join("event.md")).unwrap();
    let hits = service
        .call(|svc, _| svc.find_relevant("event", dir.path().to_str().unwrap(), &opts))
        .unwrap()
        .unwrap();
    assert!(hits.is_empty());

    fts_fiber.dispose().await.unwrap();
    let hits = service
        .call(|svc, _| svc.find_relevant("rust", dir.path().to_str().unwrap(), &opts))
        .unwrap()
        .unwrap();
    assert!(hits.is_empty());
    index_fiber.dispose().await.unwrap();
    fs_fiber.dispose().await.unwrap();
}
