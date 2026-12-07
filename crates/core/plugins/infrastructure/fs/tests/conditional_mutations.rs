//! Error precedence for versioned changes at the public local service boundary.
use codeagent_plugin_fs::{Activation, Factory, FileSystemConfig, FileSystemPlugin};
use cordis_plugin_sdk::Runtime;
use core_contracts::CancellationToken;
use fs_contracts::{
    FileSystemService, FsEditRequest, FsErrorCode, FsMoveOptions, FsMutationGuard, FsPatchHunk,
    FsWriteIntent,
};
use std::{fs, path::Path};

async fn mount(runtime: &Runtime, root: &Path) -> (Activation, FileSystemService) {
    let ctx = runtime.context();
    let mut config = FileSystemConfig::new(root);
    config.max_text_bytes = 8;
    let activation = Factory
        .activate(&ctx, FileSystemPlugin, config)
        .await
        .unwrap();
    let files = ctx
        .get::<FileSystemService>()
        .unwrap()
        .call(|files, _| files.clone())
        .unwrap();
    (activation, files)
}

fn edit(to: &str) -> FsEditRequest {
    FsEditRequest {
        old_string: "old".into(),
        new_string: to.into(),
        replace_all: false,
    }
}

fn patch(to: &str) -> Vec<FsPatchHunk> {
    vec![FsPatchHunk {
        line_number: 1,
        context: None,
        old_lines: vec!["old".into()],
        new_lines: vec![to.into()],
        is_end_of_file: true,
    }]
}

/// # Brief
/// An unreachable previous version conflicts on both sides of a move and on single-file changes.
#[tokio::test]
async fn a_replaced_parent_invalidates_observed_mutation_versions() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("file"), "old").unwrap();
    fs::write(root.path().join("other"), "other").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, files) = mount(&runtime, root.path()).await;
    let signal = CancellationToken::new();
    let target = files
        .resolve(Path::new("folder/file"), None, &signal)
        .await
        .unwrap();
    let other = files
        .resolve(Path::new("other"), None, &signal)
        .await
        .unwrap();
    let version = files.stat(&target, &signal).await.unwrap().unwrap().version;
    let guard = FsMutationGuard::IfVersion(version.clone());
    let replace = FsWriteIntent::ReplaceIfVersion { version };
    fs::rename(&folder, root.path().join("moved")).unwrap();
    fs::write(&folder, "parent").unwrap();

    let from_missing = FsMoveOptions {
        source_guard: guard.clone(),
        destination_intent: FsWriteIntent::Unconditional,
        hunks: None,
    };
    let to_missing = FsMoveOptions {
        source_guard: FsMutationGuard::Any,
        destination_intent: replace.clone(),
        hunks: None,
    };
    let errors = [
        files
            .write_text(&target, "new", replace, &signal)
            .await
            .unwrap_err()
            .code,
        files
            .edit_text(&target, &edit("new"), guard.clone(), &signal)
            .await
            .unwrap_err()
            .code,
        files
            .patch_text(&target, &patch("new"), guard.clone(), &signal)
            .await
            .unwrap_err()
            .code,
        files
            .delete_file(&target, guard, &signal)
            .await
            .unwrap_err()
            .code,
        files
            .move_file(&target, &other, &from_missing, &signal)
            .await
            .unwrap_err()
            .code,
        files
            .move_file(&other, &target, &to_missing, &signal)
            .await
            .unwrap_err()
            .code,
    ];
    assert_eq!(errors, [FsErrorCode::StaleVersion; 6]);
    assert_eq!(
        files
            .write_text(&target, "create", FsWriteIntent::CreateIfAbsent, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotFound
    );
    assert_eq!(fs::read(&folder).unwrap(), b"parent");
    assert_eq!(fs::read(root.path().join("moved/file")).unwrap(), b"old");
    assert_eq!(fs::read(root.path().join("other")).unwrap(), b"other");
    activation.deactivate().await.unwrap();
}

/// # Brief
/// Oversized text cannot mask a stale version or a request to move a file onto itself.
#[tokio::test]
async fn mutation_identity_errors_precede_oversized_inputs() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (activation, files) = mount(&runtime, root.path()).await;
    let signal = CancellationToken::new();
    let target = files
        .resolve(Path::new("file"), None, &signal)
        .await
        .unwrap();
    let initial = files
        .write_text(&target, "old", FsWriteIntent::CreateIfAbsent, &signal)
        .await
        .unwrap();
    let version = initial.version.unwrap();
    files
        .write_text(
            &target,
            "current",
            FsWriteIntent::ReplaceIfVersion {
                version: version.clone(),
            },
            &signal,
        )
        .await
        .unwrap();
    let stale = FsMutationGuard::IfVersion(version.clone());
    let other = files
        .resolve(Path::new("other"), None, &signal)
        .await
        .unwrap();
    fs::write(root.path().join("other"), "other").unwrap();
    let huge = "oversized";
    let mut options = FsMoveOptions {
        source_guard: stale.clone(),
        destination_intent: FsWriteIntent::CreateIfAbsent,
        hunks: Some(patch(huge)),
    };
    let errors = [
        files
            .edit_text(&target, &edit(huge), stale.clone(), &signal)
            .await
            .unwrap_err()
            .code,
        files
            .patch_text(&target, &patch(huge), stale, &signal)
            .await
            .unwrap_err()
            .code,
        files
            .move_file(&target, &target, &options, &signal)
            .await
            .unwrap_err()
            .code,
    ];
    assert_eq!(
        errors,
        [
            FsErrorCode::StaleVersion,
            FsErrorCode::StaleVersion,
            FsErrorCode::SameTarget
        ]
    );
    assert_eq!(
        files
            .move_file(&target, &other, &options, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::StaleVersion
    );
    options.source_guard = FsMutationGuard::Any;
    options.destination_intent = FsWriteIntent::ReplaceIfVersion { version };
    assert_eq!(
        files
            .move_file(&other, &target, &options, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::StaleVersion
    );
    options.destination_intent = FsWriteIntent::Unconditional;
    assert_eq!(
        files
            .move_file(&other, &target, &options, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::TooLarge
    );
    assert_eq!(
        files
            .patch_text(&target, &patch(huge), FsMutationGuard::Any, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::TooLarge
    );
    assert_eq!(
        files
            .edit_text(&target, &edit(huge), FsMutationGuard::Any, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::TooLarge
    );
    assert_eq!(fs::read(root.path().join("file")).unwrap(), b"current");
    assert_eq!(fs::read(root.path().join("other")).unwrap(), b"other");
    activation.deactivate().await.unwrap();
}
