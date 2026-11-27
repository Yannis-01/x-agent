//! 可信记忆插件的持久化与上下文边界测试。

use codeagent_plugin_memory_management::{MemorySearchLimits, MemoryWrite, SqliteMemory};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{CallContext, WorkspaceId};
use std::time::{Duration, Instant};

const NOW: &str = "2026-11-22T00:00:00Z";
const LIMITS: MemorySearchLimits = MemorySearchLimits {
    max_results: 8,
    max_snippet_bytes: 4096,
};

fn context(subject: &str, workspace: Option<&str>, session: Option<&str>) -> CallContext {
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        subject.into(),
    );
    context.workspace_id = workspace.map(WorkspaceId::from);
    context.session_id = session.map(Into::into);
    context
}

fn write<'a>(id: &'a str, content: &'a str, digest: &'a str) -> MemoryWrite<'a> {
    MemoryWrite {
        document_id: id,
        source_type: "session_summary",
        content,
        content_digest: digest,
        schema_version: "v1",
        now: NOW,
    }
}

fn prepare(store: &SqliteStore) {
    for (workspace, subject) in [("w", "u"), ("w2", "u"), ("w3", "other")] {
        store
            .create_workspace(workspace, subject, workspace, "p", NOW)
            .unwrap();
    }
    for (session, workspace) in [("s", "w"), ("s2", "w"), ("s3", "w2")] {
        store
            .create_session(session, workspace, "c", "2027-02-20T00:00:00Z", NOW)
            .unwrap();
    }
}

#[test]
fn memory_is_persistent_unicode61_and_returns_citations() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.sqlite");
    let context = context("u", Some("w"), Some("s"));
    {
        let store = SqliteStore::open(&path).unwrap();
        prepare(&store);
        SqliteMemory::new(store)
            .insert(&context, write("doc", "Café integration", "digest"))
            .unwrap();
    }

    let memory = SqliteMemory::new(SqliteStore::open(&path).unwrap());
    let hits = memory.search(&context, "CAFE", LIMITS).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].reference_id, "doc");
    assert_eq!(hits[0].session_id.as_deref(), Some("s"));
    assert_eq!(hits[0].source_type, "session_summary");
    assert!(hits[0].snippet.contains("[Café]"));
    assert!(memory.search(&context, "caf", LIMITS).unwrap().is_empty());

    memory.delete(&context, "doc", NOW).unwrap();
    assert!(memory.search(&context, "cafe", LIMITS).unwrap().is_empty());
}

#[test]
fn search_and_mutations_are_bounded_by_the_persisted_scope() {
    let store = SqliteStore::open_in_memory().unwrap();
    prepare(&store);
    let memory = SqliteMemory::new(store);
    let workspace = context("u", Some("w"), None);
    let current = context("u", Some("w"), Some("s"));
    let sibling = context("u", Some("w"), Some("s2"));
    for (id, scope) in [
        ("workspace", workspace.clone()),
        ("current", current.clone()),
        ("sibling", sibling.clone()),
        ("elsewhere", context("u", Some("w2"), None)),
        ("another-owner", context("other", Some("w3"), None)),
    ] {
        memory.insert(&scope, write(id, "needle", id)).unwrap();
    }

    let hits = memory.search(&current, "needle", LIMITS).unwrap();
    assert_eq!(
        hits.iter()
            .map(|hit| hit.reference_id.as_str())
            .collect::<Vec<_>>(),
        ["current", "workspace"],
    );
    let hits = memory.search(&workspace, "needle", LIMITS).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].reference_id, "workspace");

    for invalid in [
        context("other", Some("w"), None),
        context("u", Some("w"), Some("s3")),
        context("u", None, Some("s")),
        context("u", Some("w"), Some("unknown")),
    ] {
        assert!(memory.search(&invalid, "needle", LIMITS).is_err());
        assert!(
            memory
                .insert(&invalid, write("invalid", "needle", "invalid"))
                .is_err()
        );
    }
    assert!(memory.delete(&sibling, "current", NOW).is_err());
    assert!(memory.delete(&current, "workspace", NOW).is_err());
    assert_eq!(memory.search(&current, "needle", LIMITS).unwrap().len(), 2);
}

#[test]
fn search_handles_literal_text_deduplicates_and_honors_utf8_budget() {
    let store = SqliteStore::open_in_memory().unwrap();
    prepare(&store);
    let memory = SqliteMemory::new(store);
    let context = context("u", Some("w"), None);
    for (id, digest, content) in [
        ("a", "digest1", "记忆 recovery"),
        ("b", "digest1", "记忆 recovery"),
        ("c", "digest2", "运行 memory"),
    ] {
        memory.insert(&context, write(id, content, digest)).unwrap();
    }

    let two_results = MemorySearchLimits {
        max_results: 2,
        ..LIMITS
    };
    let hits = memory
        .search(&context, "记忆 \"运行\" : *", two_results)
        .unwrap();
    // 更少出现的检索词排序靠前，重复内容只保留稳定引用。
    assert_eq!(
        hits.iter()
            .map(|hit| hit.reference_id.as_str())
            .collect::<Vec<_>>(),
        ["c", "a"]
    );

    let limits = MemorySearchLimits {
        max_snippet_bytes: 5,
        ..LIMITS
    };
    let hits = memory.search(&context, "记忆", limits).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet, "[记");
    assert!(
        memory
            .search(&context, "  \"+\"", LIMITS)
            .unwrap()
            .is_empty()
    );
    let limits = MemorySearchLimits {
        max_results: 0,
        ..LIMITS
    };
    assert!(memory.search(&context, "记忆", limits).unwrap().is_empty());

    let mut long_query = (0..300)
        .map(|n| format!("unmatched{n} "))
        .collect::<String>();
    long_query.push_str("记忆");
    assert_eq!(
        memory.search(&context, &long_query, LIMITS).unwrap().len(),
        1
    );
}
