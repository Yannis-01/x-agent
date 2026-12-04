//! Actual FS + Native rg + ISEP acceptance, with explicitly named metadata fault seams.
#[path = "support/directory.rs"]
#[allow(dead_code)]
mod directory;
#[path = "support/grep_files.rs"]
mod file_support;
#[path = "support/runtime.rs"]
mod runtime_support;
#[path = "support/grep_engine.rs"]
mod support;

use codeagent_plugin_tool_fs_search::*;
use file_support::*;
use fs_contracts::{FileSystemService, FsErrorCode};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use support::*;
use tool_execution_contracts::*;

fn set_modified(path: &Path, seconds: u64) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)),
        )
        .unwrap();
}

fn paths(output: GrepEngineOutput) -> (Vec<std::path::PathBuf>, bool) {
    match output {
        GrepEngineOutput::Files { paths, truncated } => (paths, truncated),
        _ => panic!("wrong mode"),
    }
}

#[tokio::test]
async fn actual_metadata_orders_all_matches_before_pagination_and_breaks_ties_by_path() {
    let f = Fixture::new().await;
    let a = f.file("main/a.txt", "hit\n");
    let b = f.file("main/b.txt", "hit\n");
    let c = f.file("main/c.txt", "hit\n");
    let z = f.file("main/z.txt", "hit\n");
    for (path, seconds) in [(&a, 10), (&b, 30), (&c, 30), (&z, 50)] {
        set_modified(path, seconds);
    }
    let first = paths(
        f.run(f.query(
            f.main.clone(),
            GrepMode::FilesWithMatches(GrepPage {
                head_limit: 1,
                offset: 0,
            }),
        ))
        .await
        .unwrap(),
    );
    let middle = paths(
        f.run(f.query(
            f.main.clone(),
            GrepMode::FilesWithMatches(GrepPage {
                head_limit: 2,
                offset: 1,
            }),
        ))
        .await
        .unwrap(),
    );
    let all = paths(
        f.run(f.query(
            f.main.clone(),
            GrepMode::FilesWithMatches(GrepPage {
                head_limit: 0,
                offset: 0,
            }),
        ))
        .await
        .unwrap(),
    );
    let outside_page = paths(
        f.run(f.query(
            f.main.clone(),
            GrepMode::FilesWithMatches(GrepPage {
                head_limit: 2,
                offset: 99,
            }),
        ))
        .await
        .unwrap(),
    );
    let attempts = f.kia.checked.load(std::sync::atomic::Ordering::SeqCst);
    f.close().await;
    assert_eq!(
        first,
        (vec![z.clone()], true),
        "the last engine path must become the first result"
    );
    assert_eq!(middle, (vec![b.clone(), c.clone()], true));
    assert_eq!(all, (vec![z, b, c, a], false));
    assert_eq!(outside_page, (Vec::new(), false));
    assert_eq!(attempts, 0);
}

#[tokio::test]
async fn missing_or_retired_roots_fail_before_any_native_process_is_created() {
    let f = Fixture::new().await;
    let before = f.native.snapshot().released_total;
    for mode in [
        GrepMode::Content(GrepPage::default()),
        GrepMode::Count(GrepPage::default()),
        GrepMode::FilesWithMatches(GrepPage::default()),
    ] {
        assert!(matches!(
            f.run(f.query(f.root.path().join("missing"), mode)).await,
            Err(ToolRuntimeError::InvalidInput { .. })
        ));
    }
    assert!(
        f.fs_fiber
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    f.fs.retired
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let retired = f
        .run(f.query(
            f.main.clone(),
            GrepMode::FilesWithMatches(GrepPage::default()),
        ))
        .await;
    let after = f.native.snapshot();
    f.close().await;
    assert!(matches!(retired, Err(ToolRuntimeError::Unavailable)));
    assert_eq!(before, after.released_total);
    assert_eq!(after.occupied, 0);
}

#[tokio::test]
async fn files_filtering_runs_after_sorted_pagination_without_refilling_a_denied_page() {
    let f = Fixture::new().await;
    let a = f.file("external/a.txt", "hit SECRET\n");
    let b = f.file("external/b.txt", "hit PUBLIC\n");
    set_modified(&a, 20);
    set_modified(&b, 10);
    f.protect(&a);
    let first = paths(
        f.run(f.query(
            f.root.path().join("external"),
            GrepMode::FilesWithMatches(GrepPage {
                head_limit: 1,
                offset: 0,
            }),
        ))
        .await
        .unwrap(),
    );
    let next = paths(
        f.run(f.query(
            f.root.path().join("external"),
            GrepMode::FilesWithMatches(GrepPage {
                head_limit: 1,
                offset: 1,
            }),
        ))
        .await
        .unwrap(),
    );
    let attempts = f.kia.checked.load(std::sync::atomic::Ordering::SeqCst);
    f.close().await;
    assert_eq!(first, (Vec::new(), true));
    assert_eq!(next, (vec![b], false));
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn files_kia_sampling_checks_only_the_first_fifty_unique_outside_paths_after_ordering() {
    let f = Fixture::new().await;
    for index in 0..51 {
        let file = f.file(&format!("external/{index:02}.txt"), "hit\nhit\n");
        set_modified(&file, 10);
        f.protect(&file);
    }
    let output = paths(
        f.run(f.query(
            f.root.path().join("external"),
            GrepMode::FilesWithMatches(GrepPage {
                head_limit: 0,
                offset: 0,
            }),
        ))
        .await
        .unwrap(),
    );
    let attempts = f.kia.checked.load(std::sync::atomic::Ordering::SeqCst);
    let expected = f.root.path().join("external/50.txt");
    f.close().await;
    assert_eq!(output, (vec![expected], false));
    assert_eq!(attempts, 50);
}

#[tokio::test]
async fn deletion_and_explicit_metadata_fault_seams_keep_paths_at_epoch_after_observing_every_hit()
{
    let f = Fixture::new().await;
    let deleted = f.file("main/a-deleted.txt", "hit\n");
    let denied = f.file("main/b-denied.txt", "hit\n");
    let no_time = f.file("main/c-unknown-time.txt", "hit\n");
    let normal = f.file("main/z-normal.txt", "hit\n");
    set_modified(&normal, 100);
    let (files, observations) = MetadataSeam::new(
        f.files.clone(),
        [
            (deleted.clone(), Fault::Delete),
            (denied.clone(), Fault::Error(FsErrorCode::PermissionDenied)),
            (no_time.clone(), Fault::NoTime),
        ],
    );
    let engine = GrepEngine::new(
        f.options.clone(),
        f.subprocess.clone(),
        f.kia.clone(),
        Arc::new(FileSystemService::new(files)),
    )
    .unwrap();
    let output = paths(
        engine
            .execute(
                f.query(
                    f.main.clone(),
                    GrepMode::FilesWithMatches(GrepPage {
                        head_limit: 0,
                        offset: 0,
                    }),
                ),
                &f.context(),
                &f.generation,
            )
            .await
            .unwrap(),
    );
    let observed = observations.lock().unwrap().clone();
    let root = f.main.clone();
    let deletion_is_real = !deleted.exists();
    f.close().await;
    assert!(deletion_is_real);
    assert_eq!(
        output,
        (
            vec![
                normal.clone(),
                deleted.clone(),
                denied.clone(),
                no_time.clone()
            ],
            false
        )
    );
    assert_eq!(observed.len(), 5);
    for path in [root, deleted, denied, no_time, normal] {
        assert!(observed.contains(&path));
    }
}

#[tokio::test]
async fn metadata_control_errors_are_never_downgraded_to_files_success() {
    for (code, cancelled) in [
        (FsErrorCode::Unavailable, false),
        (FsErrorCode::Aborted, true),
    ] {
        let f = Fixture::new().await;
        let file = f.file("main/hit.txt", "hit\n");
        let (files, _) = MetadataSeam::new(f.files.clone(), [(file, Fault::Error(code))]);
        let engine = GrepEngine::new(
            f.options.clone(),
            f.subprocess.clone(),
            f.kia.clone(),
            Arc::new(FileSystemService::new(files)),
        )
        .unwrap();
        let result = engine
            .execute(
                f.query(
                    f.main.clone(),
                    GrepMode::FilesWithMatches(GrepPage::default()),
                ),
                &f.context(),
                &f.generation,
            )
            .await;
        f.close().await;
        assert!(if cancelled {
            matches!(result, Err(ToolRuntimeError::Cancelled))
        } else {
            matches!(result, Err(ToolRuntimeError::Unavailable))
        });
    }
}
