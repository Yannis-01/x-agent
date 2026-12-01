//! Line-window reads of the file service.

use codeagent_plugin_fs::{Activation, Factory, FileSystemConfig, FileSystemPlugin};
use cordis_plugin_sdk::Runtime;
use core_contracts::{
    CancellationToken,
    fs::{FsErrorCode, FsLineRange, FsLineRange as Range, FsMutationOwner},
};
use core_services::base::FileSystemService;
use std::{path::Path, sync::Arc};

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

fn lines(count: usize) -> String {
    (1..=count).map(|index| format!("l{index}\n")).collect()
}

/// SDV for a window inside the file.
/// # Brief
/// Lines 10..20 of a 100-line file come back verbatim with the effective range,
/// no truncation and the total line count.
#[tokio::test]
async fn sdv_window_inside_the_file_returns_the_requested_lines() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), lines(100)).unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let slice = mounted
        .fs
        .read_text_range(
            &target,
            FsLineRange { start: 10, end: 20 },
            4096,
            &mounted.signal,
        )
        .await
        .unwrap();

    assert_eq!(
        slice.text,
        (10_u32..=20_u32)
            .map(|index| format!("l{index}\n"))
            .collect::<String>()
    );
    assert_eq!(slice.range, FsLineRange { start: 10, end: 20 });
    assert!(!slice.truncated);
    assert_eq!(slice.total_lines, 100);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a window extending past the end of the file.
/// # Brief
/// Lines 90..200 of a 100-line file come back as 90..100 without truncation.
#[tokio::test]
async fn sdv_window_past_the_end_is_clamped_to_the_last_line() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), lines(100)).unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let slice = mounted
        .fs
        .read_text_range(
            &target,
            FsLineRange {
                start: 90,
                end: 200,
            },
            4096,
            &mounted.signal,
        )
        .await
        .unwrap();

    assert_eq!(
        slice.text,
        (90_u32..=100_u32)
            .map(|index| format!("l{index}\n"))
            .collect::<String>()
    );
    assert_eq!(
        slice.range,
        FsLineRange {
            start: 90,
            end: 100
        }
    );
    assert!(!slice.truncated);
    assert_eq!(slice.total_lines, 100);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for the byte limit.
/// # Brief
/// A 12-byte limit over lines 10..20 returns exactly three lines, narrows the
/// range and marks the slice truncated.
#[tokio::test]
async fn sdv_byte_limit_truncates_at_a_line_boundary() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), lines(100)).unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let slice = mounted
        .fs
        .read_text_range(
            &target,
            FsLineRange { start: 10, end: 20 },
            12,
            &mounted.signal,
        )
        .await
        .unwrap();

    assert_eq!(slice.text, "l10\nl11\nl12\n");
    assert_eq!(slice.range, FsLineRange { start: 10, end: 12 });
    assert!(slice.truncated);
    assert_eq!(slice.total_lines, 100);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a window starting below one.
/// # Brief
/// Range 0..5 fails with NotFound.
#[tokio::test]
async fn sdv_window_start_below_one_is_rejected() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), lines(100)).unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let error = mounted
        .fs
        .read_text_range(&target, Range { start: 0, end: 5 }, 4096, &mounted.signal)
        .await
        .expect_err("a start below one is rejected");

    assert_eq!(error.code, FsErrorCode::NotFound);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a window whose end precedes its start.
/// # Brief
/// Range 5..2 fails with NotFound.
#[tokio::test]
async fn sdv_window_end_before_start_is_rejected() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), lines(100)).unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let error = mounted
        .fs
        .read_text_range(&target, Range { start: 5, end: 2 }, 4096, &mounted.signal)
        .await
        .expect_err("an inverted range is rejected");

    assert_eq!(error.code, FsErrorCode::NotFound);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a window starting past the last line.
/// # Brief
/// Range 101..110 on a 100-line file fails with NotFound.
#[tokio::test]
async fn sdv_window_start_past_the_last_line_is_rejected() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), lines(100)).unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let error = mounted
        .fs
        .read_text_range(
            &target,
            Range {
                start: 101,
                end: 110,
            },
            4096,
            &mounted.signal,
        )
        .await
        .expect_err("a start past the last line is rejected");

    assert_eq!(error.code, FsErrorCode::NotFound);
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a model-driven window read recording its range.
/// # Brief
/// `read_text_range_for(2..3)` leaves a probe result with range 2..3.
#[tokio::test]
async fn sdv_window_read_for_records_the_effective_range() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), lines(5)).unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();
    let owner = FsMutationOwner {
        session_id: core_contracts::SessionId::new("s"),
        subject_id: core_contracts::SubjectId::new("user"),
        workspace_id: None,
    };

    mounted
        .fs
        .read_text_range_for(
            &owner,
            &target,
            Range { start: 2, end: 3 },
            4096,
            &mounted.signal,
        )
        .await
        .unwrap();

    assert_eq!(
        mounted
            .fs
            .probe_read_state(&owner, &target)
            .and_then(|state| state.range),
        Some(Range { start: 2, end: 3 })
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for CRLF content in a window read.
/// # Brief
/// `a\r\nb\r\nc` read as 1..2 keeps the carriage returns; the file has two lines.
#[tokio::test]
async fn sdv_crlf_file_keeps_carriage_returns_in_the_slice() {
    let mounted = mount().await;
    std::fs::write(mounted.workspace.path().join("note.txt"), "a\r\nb\r\nc").unwrap();
    let target = mounted
        .fs
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let slice = mounted
        .fs
        .read_text_range(&target, Range { start: 1, end: 2 }, 4096, &mounted.signal)
        .await
        .unwrap();

    assert_eq!(slice.text, "a\r\nb\r\n");
    assert_eq!(slice.total_lines, 2);
    mounted.activation.deactivate().await.unwrap();
}
