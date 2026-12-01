//! 恢复演练使用的领域夹具及只读投影。

use super::*;
use rusqlite::params;
use serde::Serialize;

pub(super) fn populate_domain_data(
    store: &SqliteStore,
    data: &Path,
) -> Vec<(PathBuf, &'static [u8])> {
    for (id, term) in [
        ("drill-retained", "recoveryvisible"),
        ("drill-retired", "recoveryretired"),
    ] {
        store
            .insert_memory_document(
                id,
                "local-user",
                "workspace-local",
                Some(SESSION),
                "fact",
                term,
                &hash(term.as_bytes()),
                "v1",
                NOW,
            )
            .unwrap();
    }
    store.delete_memory_document("drill-retired", NOW).unwrap();
    fs::create_dir_all(data.join("attachments")).unwrap();
    let mut files = Vec::new();
    for (id, bytes) in [KEEP, COLLECT] {
        let digest = hash(bytes);
        let reference = format!("attachments/{digest}");
        let path = data.join(&reference);
        fs::write(&path, bytes).unwrap();
        files.push((path, bytes));
        store
            .create_attachment(
                id,
                "local-user",
                &reference,
                &digest,
                bytes.len() as i64,
                "text/plain",
                NOW,
            )
            .unwrap();
        store
            .add_attachment_reference(id, SESSION, None, None, "message", NOW)
            .unwrap();
    }
    store
        .add_attachment_reference(KEEP.0, OTHER, None, None, "message", NOW)
        .unwrap();
    store
        .remove_attachment_reference(COLLECT.0, SESSION, "message", ELIGIBLE)
        .unwrap();
    files
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub(super) struct DomainProjection {
    integrity_check: String,
    foreign_key_violations: u64,
    visible_fts_documents: Vec<String>,
    retired_fts_hits: u64,
    soft_deleted_documents: u64,
    attachments: Vec<AttachmentState>,
    reference_edges: Vec<ReferenceEdge>,
    gc_jobs: Vec<GcState>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct AttachmentState {
    id: String,
    state: String,
    content_digest: String,
    stored_references: u64,
    actual_references: u64,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct GcState {
    id: String,
    attachment_id: String,
    state: String,
    attempts: u64,
    eligible_at: String,
    last_error: Option<String>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct ReferenceEdge {
    attachment_id: String,
    session_id: String,
    kind: String,
}

pub(super) fn project(database: &Connection) -> DomainProjection {
    let attachments = database
        .prepare(
            "SELECT attachment_id, state, content_digest, ref_count,
         (SELECT COUNT(*) FROM attachment_references r WHERE r.attachment_id=a.attachment_id)
         FROM attachments a ORDER BY attachment_id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok(AttachmentState {
                id: row.get(0)?,
                state: row.get(1)?,
                content_digest: row.get(2)?,
                stored_references: row.get(3)?,
                actual_references: row.get(4)?,
            })
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let reference_edges = database
        .prepare(
            "SELECT attachment_id, session_id, reference_kind FROM attachment_references
        ORDER BY attachment_id, session_id, reference_kind",
        )
        .unwrap()
        .query_map([], |row| {
            Ok(ReferenceEdge {
                attachment_id: row.get(0)?,
                session_id: row.get(1)?,
                kind: row.get(2)?,
            })
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let gc_jobs = database
        .prepare(
            "SELECT job_id, attachment_id, state, attempts, eligible_at, last_error
        FROM attachment_gc_jobs ORDER BY job_id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok(GcState {
                id: row.get(0)?,
                attachment_id: row.get(1)?,
                state: row.get(2)?,
                attempts: row.get(3)?,
                eligible_at: row.get(4)?,
                last_error: row.get(5)?,
            })
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    // 正向检索核对来源文档，反向检索直接查 FTS，避免外部内容表的过滤掩盖残留词项。
    let visible_fts_documents = database.prepare("SELECT m.document_id FROM memory_documents_fts
        JOIN memory_documents m ON m.rowid=memory_documents_fts.rowid
        WHERE memory_documents_fts MATCH ?1 AND m.owner_id='local-user' AND m.session_id=?2 AND m.deleted_at IS NULL
        ORDER BY m.document_id").unwrap()
        .query_map(params!["recoveryvisible", SESSION], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    let retired_fts_hits = database.query_row(
        "SELECT COUNT(*) FROM memory_documents_fts WHERE memory_documents_fts MATCH 'recoveryretired'",
        [], |row| row.get(0),
    ).unwrap();
    DomainProjection {
        integrity_check: database
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .unwrap(),
        foreign_key_violations: count(database, "SELECT COUNT(*) FROM pragma_foreign_key_check"),
        visible_fts_documents,
        retired_fts_hits,
        soft_deleted_documents: count(
            database,
            "SELECT COUNT(*) FROM memory_documents WHERE deleted_at IS NOT NULL",
        ),
        attachments,
        reference_edges,
        gc_jobs,
    }
}

pub(super) fn assert_fixture(value: &DomainProjection) {
    assert_eq!(value.integrity_check, "ok");
    assert_eq!(value.foreign_key_violations, 0);
    assert_eq!(value.visible_fts_documents, ["drill-retained"]);
    assert_eq!(
        (value.retired_fts_hits, value.soft_deleted_documents),
        (0, 1)
    );
    assert_eq!(value.attachments.len(), 2);
    for (row, (id, bytes), state, refs) in [
        (&value.attachments[0], KEEP, "Available", 2),
        (&value.attachments[1], COLLECT, "PendingDelete", 0),
    ] {
        assert_eq!(row.id, id);
        assert_eq!(row.state, state);
        assert_eq!(row.content_digest, hash(bytes));
        assert_eq!((row.stored_references, row.actual_references), (refs, refs));
    }
    assert_eq!(
        value.reference_edges,
        [SESSION, OTHER].map(|session| ReferenceEdge {
            attachment_id: KEEP.0.into(),
            session_id: session.into(),
            kind: "message".into(),
        })
    );
    assert_eq!(
        value.gc_jobs,
        [GcState {
            id: format!("gc-{}-{ELIGIBLE}", COLLECT.0),
            attachment_id: COLLECT.0.into(),
            state: "Pending".into(),
            attempts: 0,
            eligible_at: ELIGIBLE.into(),
            last_error: None,
        }]
    );
}
