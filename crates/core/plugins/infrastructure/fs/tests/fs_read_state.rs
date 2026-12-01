//! Read-before-write contract of the model-driven entry points.

use codeagent_plugin_fs::{Activation, Factory, FileSystemConfig, FileSystemPlugin};
use cordis_plugin_sdk::Runtime;
use core_contracts::{
    CancellationToken, SessionId, SubjectId,
    fs::{
        FsErrorCode, FsLineRange, FsLiteralEdit, FsMutationOwner, FsTarget, FsWriteIntent,
        FsWriteOperation,
    },
};
use core_services::base::FileSystemService;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

struct Mounted {
    _runtime: Runtime,
    fs: Arc<FileSystemService>,
    activation: Activation,
    workspace: tempfile::TempDir,
    signal: CancellationToken,
}

async fn mount() -> Mounted {
    let workspace = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    Mounted {
        _runtime: runtime,
        fs,
        activation,
        workspace,
        signal: CancellationToken::new(),
    }
}

fn owner(session: &str) -> FsMutationOwner {
    FsMutationOwner {
        session_id: SessionId::new(session),
        subject_id: SubjectId::new("user"),
        workspace_id: None,
    }
}

fn edit(old: &str, new: &str) -> FsLiteralEdit {
    FsLiteralEdit {
        old_string: old.into(),
        new_string: new.into(),
        replace_all: false,
    }
}

fn lines(count: usize) -> String {
    (1..=count).map(|index| format!("l{index}\n")).collect()
}

impl Mounted {
    async fn target(&self, name: &str) -> FsTarget {
        self.fs
            .resolve(Path::new(name), None, &self.signal)
            .await
            .unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.workspace.path().join(name)
    }

    async fn write_for(
        &self,
        owner: &FsMutationOwner,
        target: &FsTarget,
        content: &str,
        touched: Option<FsLineRange>,
    ) -> Result<core_contracts::fs::FsWriteOutcome, core_contracts::fs::FsError> {
        self.fs
            .write_text_for(owner, target, content, touched, None, &self.signal)
            .await
    }
}

/// SDV for an existing file that was never read.
/// # Brief
/// `write_text_for` without a read fails with NotObserved and leaves the file untouched.
#[tokio::test]
async fn sdv_write_without_read_is_rejected_and_leaves_the_file_untouched() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;

    let error = mounted
        .write_for(&owner("s"), &target, "new", None)
        .await
        .expect_err("a write without a read is rejected");

    assert_eq!(error.code, FsErrorCode::NotObserved);
    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "old"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a missing target.
/// # Brief
/// `write_text_for` on a path that does not exist creates it with operation Create.
#[tokio::test]
async fn sdv_write_to_missing_target_creates_it() {
    let mounted = mount().await;
    let target = mounted.target("new.txt").await;

    let outcome = mounted
        .write_for(&owner("s"), &target, "new", None)
        .await
        .unwrap();

    assert_eq!(outcome.operation, FsWriteOperation::Create);
    assert_eq!(
        std::fs::read_to_string(mounted.path("new.txt")).unwrap(),
        "new"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a write after an unchanged read.
/// # Brief
/// Read, then write; the outcome is Update and the file holds the new content.
#[tokio::test]
async fn sdv_write_after_read_updates_the_file() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();

    let outcome = mounted
        .write_for(&owner, &target, "new", None)
        .await
        .unwrap();

    assert_eq!(outcome.operation, FsWriteOperation::Update);
    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "new"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a write based on a stale read.
/// # Brief
/// An external write between the read and the write makes the write StaleVersion
/// and preserves the external content.
#[tokio::test]
async fn sdv_external_change_after_read_is_stale_and_preserved() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();
    std::fs::write(mounted.path("note.txt"), "external").unwrap();

    let error = mounted
        .write_for(&owner, &target, "new", None)
        .await
        .expect_err("a stale write is rejected");

    assert_eq!(error.code, FsErrorCode::StaleVersion);
    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "external"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for consecutive writes without a new read.
/// # Brief
/// A successful write records the written content, so the second write succeeds.
#[tokio::test]
async fn sdv_consecutive_writes_refresh_the_baseline() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();

    mounted
        .write_for(&owner, &target, "first", None)
        .await
        .unwrap();
    mounted
        .write_for(&owner, &target, "second", None)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "second"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a partial read without a touched range.
/// # Brief
/// Reading lines 2..3 and writing without `touched` fails with NotObserved.
#[tokio::test]
async fn sdv_partial_read_without_touched_range_is_rejected() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), lines(5)).unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_range_for(
            &owner,
            &target,
            FsLineRange { start: 2, end: 3 },
            4096,
            &mounted.signal,
        )
        .await
        .unwrap();

    let error = mounted
        .write_for(&owner, &target, &lines(5), None)
        .await
        .expect_err("a partial view without touched is rejected");

    assert_eq!(error.code, FsErrorCode::NotObserved);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a touched range inside the read range.
/// # Brief
/// Reading lines 2..3 and writing with `touched = 2..3` succeeds.
#[tokio::test]
async fn sdv_touched_range_inside_partial_read_is_accepted() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), lines(5)).unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_range_for(
            &owner,
            &target,
            FsLineRange { start: 2, end: 3 },
            4096,
            &mounted.signal,
        )
        .await
        .unwrap();

    mounted
        .write_for(
            &owner,
            &target,
            &lines(5),
            Some(FsLineRange { start: 2, end: 3 }),
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        lines(5)
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a touched range outside the read range.
/// # Brief
/// Reading lines 2..3 and writing with `touched = 2..4` fails with NotObserved.
#[tokio::test]
async fn sdv_touched_range_outside_partial_read_is_rejected() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), lines(5)).unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_range_for(
            &owner,
            &target,
            FsLineRange { start: 2, end: 3 },
            4096,
            &mounted.signal,
        )
        .await
        .unwrap();

    let error = mounted
        .write_for(
            &owner,
            &target,
            &lines(5),
            Some(FsLineRange { start: 2, end: 4 }),
        )
        .await
        .expect_err("a touched range beyond the view is rejected");

    assert_eq!(error.code, FsErrorCode::NotObserved);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for an invalid touched range.
/// # Brief
/// `touched = 0..1` and `touched = 3..2` are rejected with NotObserved.
#[tokio::test]
async fn sdv_invalid_touched_range_is_rejected() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), lines(5)).unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_range_for(
            &owner,
            &target,
            FsLineRange { start: 2, end: 3 },
            4096,
            &mounted.signal,
        )
        .await
        .unwrap();

    for touched in [
        FsLineRange { start: 0, end: 1 },
        FsLineRange { start: 3, end: 2 },
    ] {
        let error = mounted
            .write_for(&owner, &target, &lines(5), Some(touched))
            .await
            .expect_err("an invalid touched range is rejected");
        assert_eq!(error.code, FsErrorCode::NotObserved);
    }
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for writing after the session ended.
/// # Brief
/// Read, `end_session`, write: the write fails with NotObserved.
#[tokio::test]
async fn sdv_end_session_drops_the_session_records() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();
    mounted.fs.end_session(owner.session_id.clone());

    let error = mounted
        .write_for(&owner, &target, "new", None)
        .await
        .expect_err("a write after the session ended is rejected");

    assert_eq!(error.code, FsErrorCode::NotObserved);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for other sessions keeping their records.
/// # Brief
/// Sessions A and B read the same file; ending A leaves B's write accepted.
#[tokio::test]
async fn sdv_end_session_leaves_other_sessions_untouched() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;
    let first = owner("a");
    let second = owner("b");
    for owner in [&first, &second] {
        mounted
            .fs
            .read_text_for(owner, &target, &mounted.signal)
            .await
            .unwrap();
    }
    mounted.fs.end_session(first.session_id.clone());

    mounted
        .write_for(&second, &target, "from-b", None)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "from-b"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a direct edit after a session read.
/// # Brief
/// `direct_edit` changes the file after the read; the session's write is StaleVersion.
#[tokio::test]
async fn sdv_direct_edit_after_read_makes_the_write_stale() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();
    mounted
        .fs
        .direct_edit(&target, &edit("old", "new"), None, &mounted.signal)
        .await
        .unwrap();

    let error = mounted
        .write_for(&owner, &target, "mine", None)
        .await
        .expect_err("a write after a direct edit is stale");

    assert_eq!(error.code, FsErrorCode::StaleVersion);
    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "new"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for direct edit match failures.
/// # Brief
/// A missing match yields EditNotFound and an ambiguous match yields AmbiguousEdit;
/// the file is unchanged in both cases.
#[tokio::test]
async fn sdv_direct_edit_match_failures_leave_the_file_untouched() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "a a").unwrap();
    let target = mounted.target("note.txt").await;

    let missing = mounted
        .fs
        .direct_edit(&target, &edit("zz", "y"), None, &mounted.signal)
        .await
        .expect_err("a missing match is rejected");
    assert_eq!(missing.code, FsErrorCode::EditNotFound);
    let ambiguous = mounted
        .fs
        .direct_edit(&target, &edit("a", "b"), None, &mounted.signal)
        .await
        .expect_err("an ambiguous match is rejected");
    assert_eq!(ambiguous.code, FsErrorCode::AmbiguousEdit);
    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "a a"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for line endings outside a direct edit.
/// # Brief
/// Editing `b` in `a\r\nb\r\nc\n` yields `a\r\nB\r\nc\n`.
#[tokio::test]
async fn sdv_direct_edit_preserves_line_endings_outside_the_match() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "a\r\nb\r\nc\n").unwrap();
    let target = mounted.target("note.txt").await;

    mounted
        .fs
        .direct_edit(&target, &edit("b", "B"), None, &mounted.signal)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "a\r\nB\r\nc\n"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a direct edit on a missing file.
/// # Brief
/// `direct_edit` on a path that does not exist fails with NotFound and creates nothing.
#[tokio::test]
async fn sdv_direct_edit_on_missing_file_is_not_found() {
    let mounted = mount().await;
    let target = mounted.target("missing.txt").await;

    let error = mounted
        .fs
        .direct_edit(&target, &edit("a", "b"), None, &mounted.signal)
        .await
        .expect_err("a direct edit on a missing file is rejected");

    assert_eq!(error.code, FsErrorCode::NotFound);
    assert!(!mounted.path("missing.txt").exists());
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a trusted unconditional write.
/// # Brief
/// `write_text(Unconditional)` succeeds without any read.
#[tokio::test]
async fn sdv_unconditional_trusted_write_needs_no_read() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;

    mounted
        .fs
        .write_text(
            &target,
            "new",
            FsWriteIntent::Unconditional,
            None,
            &mounted.signal,
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(mounted.path("note.txt")).unwrap(),
        "new"
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a trusted read recording nothing.
/// # Brief
/// `read_text` followed by `write_text_for` fails with NotObserved.
#[tokio::test]
async fn sdv_trusted_read_records_nothing() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "old").unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text(&target, &mounted.signal)
        .await
        .unwrap();

    let error = mounted
        .write_for(&owner, &target, "new", None)
        .await
        .expect_err("a trusted read does not satisfy read-before-write");

    assert_eq!(error.code, FsErrorCode::NotObserved);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for an empty file being a complete view.
/// # Brief
/// Reading an empty file records a complete view, so a whole-file write succeeds.
#[tokio::test]
async fn sdv_empty_file_read_is_a_complete_view() {
    let mounted = mount().await;
    std::fs::write(mounted.path("note.txt"), "").unwrap();
    let target = mounted.target("note.txt").await;
    let owner = owner("s");
    mounted
        .fs
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();

    let outcome = mounted
        .write_for(&owner, &target, "new", None)
        .await
        .unwrap();

    assert_eq!(outcome.operation, FsWriteOperation::Update);
    mounted.activation.deactivate().await.unwrap();
}
