use super::*;
use crate::codeagent::file_backup::{
    FileBackup, FileHistoryStore, NewChange, NoopFileBackupEvents, backup_file_name,
};
use crate::codeagent::session_history::SessionHistory;
use crate::support::env_lock::{EnvCase, env_lock};
use crate::support::{FakeSession, assistant_message, user_message};
use context_management_contracts::session::SessionApi;
use context_management_contracts::session::service::{SessionHistoryService, SessionService};
use core_contracts::SessionId;
use std::{fs, path::PathBuf, sync::Arc};

struct Fixture {
    _environment: EnvCase,
    _dir: tempfile::TempDir,
    cwd: PathBuf,
    snapshots: PathBuf,
    id: SessionId,
    store: FileHistoryStore,
    service: FileBackup,
    session: FakeSession,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("worktree");
        let id = SessionId::from("session");
        let root = dir.path().join("backups");
        let snapshots = root.join(id.as_str());
        fs::create_dir_all(&snapshots).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let session = FakeSession::new();
        session.register(&id);
        session.change_cwd(&id, cwd.clone()).unwrap();
        session.set_messages(vec![
            user_message("m0", "first turn"),
            assistant_message("m1", "first edit"),
            user_message("m2", "second turn"),
            assistant_message("m3", "second edit"),
        ]);
        let store = FileHistoryStore::open_in_memory().unwrap();
        let service = FileBackup::new(
            store.clone(),
            Arc::new(SessionService {
                api: Box::new(session.clone()),
            }),
            Arc::new(SessionHistoryService {
                api: Box::new(SessionHistory::new()),
            }),
            Arc::new(NoopFileBackupEvents),
        )
        .with_backup_root(root);
        Self {
            _environment: env_lock(),
            _dir: dir,
            cwd,
            snapshots,
            id,
            store,
            service,
            session,
        }
    }

    fn record(&self, path: &str, index: i64, original: Option<&[u8]>) -> i64 {
        let name = backup_file_name(&content_hash(original.unwrap_or_default()), 1);
        if let Some(bytes) = original {
            fs::write(self.snapshots.join(&name), bytes).unwrap();
        }
        self.store
            .insert_change(&NewChange {
                session_id: self.id.as_str(),
                message_id: &format!("m{index}"),
                uuid: "",
                message_index: index,
                file_path: &self.cwd.join(path),
                backup_file_name: &name,
                version: 1,
                changes: r#"{"insertions":999,"deletions":999,"hunks":[]}"#,
                created_at: "",
                tool_use_id: &uuid::Uuid::new_v4().to_string(),
                created: original.is_none(),
            })
            .unwrap()
            .unwrap()
    }

    fn diff(&self, message: &str, patch: bool) -> Vec<MessageDiffFile> {
        self.service
            .message_diff(&self.id, message, patch, &self.cwd)
            .unwrap()
    }
}

#[test]
fn compares_first_live_backup_in_range_without_replaying_or_mutating_history() {
    let fixture = Fixture::new();
    let path = fixture.cwd.join("edited.txt");
    let first = fixture.record("edited.txt", 1, Some(b"old\nstable\n"));
    fixture.record("edited.txt", 3, Some(b"temporary\nstable\n"));
    fixture.record("edited.txt", 3, Some(b"intermediate\nstable\n"));
    fs::write(&path, b"final\nstable\n").unwrap();
    let all = fixture.diff("m0", true);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].path, "edited.txt");
    assert_eq!(all[0].status, "modified");
    assert_eq!((all[0].additions, all[0].deletions), (Some(1), Some(1)));
    assert_eq!(
        all[0].patch.as_deref(),
        Some("--- a/edited.txt\n+++ b/edited.txt\n@@ -1,2 +1,2 @@\n-old\n+final\n stable\n")
    );
    let last = fixture.diff("m3", true);
    assert!(
        last[0]
            .patch
            .as_ref()
            .unwrap()
            .contains("-temporary\n+final\n")
    );
    let stats = fixture.diff("m2", false);
    assert!(stats[0].patch.is_none());
    assert_eq!(stats[0].additions, Some(1));
    assert_eq!(fs::read(&path).unwrap(), b"final\nstable\n");
    assert!(!fixture.store.record(first).unwrap().unwrap().reverted);
    assert_eq!(fs::read_dir(&fixture.snapshots).unwrap().count(), 3);
    assert!(
        fixture
            .store
            .files_for_session(fixture.id.as_str())
            .unwrap()
            .is_empty()
    );
    fs::write(path, b"old\nstable\n").unwrap();
    assert!(fixture.diff("m0", true).is_empty());
}

#[test]
fn creation_deletion_and_missing_last_newline_have_unified_patch_semantics() {
    let fixture = Fixture::new();
    fixture.record("new", 1, None);
    fs::write(fixture.cwd.join("new"), "hello").unwrap();
    fixture.record("deleted", 3, Some(b"old\n"));
    fixture.record("restored", 1, None);
    fixture.record("newline", 3, Some(b"text"));
    fs::write(fixture.cwd.join("newline"), "text\n").unwrap();
    let entries = fixture.diff("m0", true);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].status, "deleted");
    assert_eq!(
        entries[0].patch.as_deref(),
        Some("--- a/deleted\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-old\n")
    );
    assert_eq!(entries[1].status, "added");
    assert_eq!(
        entries[1].patch.as_deref(),
        Some("--- /dev/null\n+++ b/new\n@@ -0,0 +1,1 @@\n+hello\n\\ No newline at end of file\n")
    );
    assert_eq!(
        entries[2].patch.as_deref(),
        Some(
            "--- a/newline\n+++ b/newline\n@@ -1,1 +1,1 @@\n-text\n\\ No newline at end of file\n+text\n"
        )
    );
}

#[test]
fn ignores_missing_reverted_and_reused_message_positions() {
    let fixture = Fixture::new();
    let old = fixture.record("reverted", 1, Some(b"already restored"));
    fixture.store.mark_reverted(old).unwrap();
    fixture.record("other-turn", 3, Some(b"untouched"));
    fixture.session.set_messages(vec![
        user_message("m0", "first turn"),
        assistant_message("m1", "edit"),
        user_message("m2", "second turn"),
        assistant_message("replacement", "different message"),
    ]);
    assert!(fixture.diff("m0", true).is_empty());
    assert!(fixture.diff("missing", true).is_empty());
    assert!(matches!(
        fixture
            .service
            .message_diff(&SessionId::from("other"), "m0", true, &fixture.cwd),
        Err(FileHistoryError::SessionNotFound)
    ));
    assert!(matches!(
        fixture
            .service
            .message_diff(&fixture.id, "m0", true, &fixture.snapshots),
        Err(FileHistoryError::OriginFileChanged)
    ));
}

#[test]
fn invalid_backup_is_not_reported_as_a_new_file() {
    let fixture = Fixture::new();
    fixture.record("file", 1, Some(b"original"));
    let backup = fixture
        .snapshots
        .join(backup_file_name(&content_hash(b"original"), 1));
    fs::write(&backup, "different").unwrap();
    assert!(matches!(
        fixture
            .service
            .message_diff(&fixture.id, "m0", true, &fixture.cwd),
        Err(FileHistoryError::Io(_))
    ));
    fs::remove_file(backup).unwrap();
    assert!(matches!(
        fixture
            .service
            .message_diff(&fixture.id, "m0", true, &fixture.cwd),
        Err(FileHistoryError::Io(_))
    ));
}

#[test]
fn binary_and_large_files_never_produce_partial_text_patches() {
    let fixture = Fixture::new();
    fixture.record("binary", 1, None);
    fixture.record("large", 3, None);
    fs::write(fixture.cwd.join("binary"), b"data\0more").unwrap();
    fs::write(fixture.cwd.join("large"), vec![b'a'; MAX_FILE_BYTES + 1]).unwrap();
    let entries = fixture.diff("m0", true);
    assert!(entries[0].is_binary);
    assert!(entries[1].is_large_file && entries[1].is_truncated);
    assert!(
        entries
            .iter()
            .all(|e| e.patch.is_none() && e.additions.is_none())
    );
}

#[test]
fn large_identical_files_are_skipped_and_long_unchanged_context_does_not_exhaust_lcs() {
    let fixture = Fixture::new();
    let large = vec![b'a'; MAX_FILE_BYTES + 1];
    fixture.record("restored", 1, Some(&large));
    fs::write(fixture.cwd.join("restored"), &large).unwrap();

    let context = "unchanged\n".repeat(3000);
    let before = format!("{context}old\n{context}");
    fixture.record("large-context", 3, Some(before.as_bytes()));
    fs::write(
        fixture.cwd.join("large-context"),
        format!("{context}new\n{context}"),
    )
    .unwrap();
    let result = fixture.diff("m0", true);
    assert_eq!(result.len(), 1);
    assert_eq!(
        (result[0].additions, result[0].deletions),
        (Some(1), Some(1))
    );
    assert!(
        result[0]
            .patch
            .as_ref()
            .unwrap()
            .contains("@@ -2998,7 +2998,7 @@")
    );
}

#[test]
fn excessive_diff_cost_reports_truncation_instead_of_whole_file_replacement() {
    let fixture = Fixture::new();
    fixture.record("file", 1, Some("before\n".repeat(1200).as_bytes()));
    fs::write(fixture.cwd.join("file"), "after\n".repeat(1200)).unwrap();
    let result = fixture.diff("m0", true);
    assert!(result[0].is_truncated);
    assert!(result[0].patch.is_none());
    assert!(result[0].additions.is_none() && result[0].deletions.is_none());
}

#[test]
fn ignores_outside_history_and_links_without_exposing_their_content() {
    let fixture = Fixture::new();
    let outside = fixture.cwd.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    let secret = outside.join("secret");
    fs::write(&secret, "outside file").unwrap();
    fixture.record(secret.to_str().unwrap(), 1, Some(b"prior"));
    fixture.record("../outside/secret", 1, Some(b"prior"));
    let sibling = ".codeagent/worktrees/another/note";
    fs::create_dir_all(fixture.cwd.join(sibling).parent().unwrap()).unwrap();
    fs::write(fixture.cwd.join(sibling), "another session").unwrap();
    fixture.record(sibling, 1, Some(b"prior"));
    fs::write(outside.join("shared"), "another outside file").unwrap();
    fs::hard_link(outside.join("shared"), fixture.cwd.join("hard")).unwrap();
    fixture.record("hard", 1, Some(b"prior"));
    assert!(fixture.diff("m0", true).is_empty());

    #[cfg(windows)]
    {
        if let Err(e) = std::os::windows::fs::symlink_dir(&outside, fixture.cwd.join("link")) {
            if e.raw_os_error() == Some(1314) {
                return;
            }
            panic!("symlink failed: {e}");
        }
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, fixture.cwd.join("link")).unwrap();
    fixture.record("link/secret", 1, Some(b"prior"));
    assert!(fixture.diff("m0", true).is_empty());
}
