use codeagent_plugin_fs::Factory;
use cordis_plugin_sdk::Runtime;
use std::time::Duration;

#[tokio::test]
async fn a_consumer_can_resolve_and_read_through_the_filesystem_service() {
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use core_contracts::CancellationToken;
    use core_services::base::FileSystemService;
    use std::path::Path;

    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("note.txt"), "first\r\n").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mount = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    let signal = CancellationToken::new();
    let target = fs
        .resolve(Path::new("note.txt"), None, &signal)
        .await
        .unwrap();
    let read = fs.read_text(&target, &signal).await.unwrap();

    assert_eq!(read.text, "first\r\n");
    assert_eq!(
        fs.stat(&target, &signal).await.unwrap().unwrap().version,
        read.version
    );
    mount.deactivate().await.unwrap();
}

#[tokio::test]
async fn only_one_writer_can_replace_the_same_observed_version() {
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use core_contracts::{
        CancellationToken,
        fs::{FsErrorCode, FsWriteIntent, FsWriteOperation},
    };
    use core_services::base::FileSystemService;
    use std::path::Path;

    let workspace = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mount = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    let signal = CancellationToken::new();
    let target = fs
        .resolve(Path::new("sub/note.txt"), None, &signal)
        .await
        .unwrap();
    let created = fs
        .write_text(&target, "old", FsWriteIntent::CreateIfAbsent, None, &signal)
        .await
        .unwrap();
    assert_eq!(created.operation, FsWriteOperation::Create);
    assert_eq!(
        fs.write_text(
            &target,
            "other",
            FsWriteIntent::CreateIfAbsent,
            None,
            &signal
        )
        .await
        .unwrap_err()
        .code,
        FsErrorCode::NotObserved
    );
    let intent = FsWriteIntent::ReplaceIfVersion {
        version: created.version.unwrap(),
    };

    let (first, second) = tokio::join!(
        fs.write_text(&target, "first", intent.clone(), None, &signal),
        fs.write_text(&target, "second", intent, None, &signal),
    );

    let (winner, loser) = if first.is_ok() {
        (first, second)
    } else {
        (second, first)
    };
    let winner = winner.unwrap();
    assert_eq!(loser.unwrap_err().code, FsErrorCode::StaleVersion);
    assert_eq!(winner.before.as_deref(), Some("old"));
    assert_eq!(
        fs.read_text(&target, &signal).await.unwrap().text,
        winner.after
    );
    mount.deactivate().await.unwrap();
}

#[tokio::test]
async fn literal_edit_preserves_crlf_and_reports_an_ambiguous_match() {
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use core_contracts::{
        CancellationToken,
        fs::{FsEditIntent, FsErrorCode, FsLiteralEdit},
    };
    use core_services::base::FileSystemService;
    use std::path::Path;

    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(
        workspace.path().join("note.txt"),
        "alpha\r\nbeta\r\nbeta\r\n",
    )
    .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mount = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    let signal = CancellationToken::new();
    let target = fs
        .resolve(Path::new("note.txt"), None, &signal)
        .await
        .unwrap();
    let original = fs.read_text(&target, &signal).await.unwrap();
    let intent = FsEditIntent::ReplaceIfVersion {
        version: original.version,
    };
    let mut edit = FsLiteralEdit {
        old_string: "beta\n".into(),
        new_string: "gamma\n".into(),
        replace_all: false,
    };

    assert_eq!(
        fs.edit_text(&target, &edit, intent.clone(), None, &signal)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::AmbiguousEdit
    );
    edit.replace_all = true;
    let result = fs
        .edit_text(&target, &edit, intent, None, &signal)
        .await
        .unwrap();
    assert_eq!(result.before, "alpha\nbeta\nbeta\n");
    assert_eq!(result.after, "alpha\ngamma\ngamma\n");
    assert_eq!(
        fs.read_text(&target, &signal).await.unwrap().text,
        "alpha\r\ngamma\r\ngamma\r\n"
    );
    mount.deactivate().await.unwrap();
}

#[tokio::test]
async fn literal_edit_keeps_bytes_outside_the_match() {
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use core_contracts::{
        CancellationToken,
        fs::{FsEditIntent, FsLiteralEdit},
    };
    use core_services::base::FileSystemService;
    use std::path::Path;

    let workspace = tempfile::tempdir().unwrap();
    let note = workspace.path().join("note.txt");
    std::fs::write(&note, "a\r\nb\r\nc\n").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mount = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    let signal = CancellationToken::new();
    let target = fs
        .resolve(Path::new("note.txt"), None, &signal)
        .await
        .unwrap();
    let edit = |old_string: &str, new_string: &str| FsLiteralEdit {
        old_string: old_string.into(),
        new_string: new_string.into(),
        replace_all: false,
    };

    // The CRLF majority styles the inserted text; the untouched LF line stays LF.
    let original = fs.read_text(&target, &signal).await.unwrap();
    let result = fs
        .edit_text(
            &target,
            &edit("b\n", "B\n"),
            FsEditIntent::ReplaceIfVersion {
                version: original.version,
            },
            None,
            &signal,
        )
        .await
        .unwrap();
    assert_eq!(result.before, "a\nb\nc\n");
    assert_eq!(result.after, "a\nB\nc\n");
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "a\r\nB\r\nc\n");

    // An LF majority keeps the single CRLF line and styles the inserted text as LF.
    std::fs::write(&note, "one\ntwo\r\nthree\nfour\n").unwrap();
    let original = fs.read_text(&target, &signal).await.unwrap();
    fs.edit_text(
        &target,
        &edit("three\n", "THREE\nmore\n"),
        FsEditIntent::ReplaceIfVersion {
            version: original.version,
        },
        None,
        &signal,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&note).unwrap(),
        "one\ntwo\r\nTHREE\nmore\nfour\n"
    );
    mount.deactivate().await.unwrap();
}

#[tokio::test]
async fn a_sandboxed_provider_waits_for_policy_and_applies_the_callers_workspace_scope() {
    use codeagent_plugin_fs::{FileAccessPolicyConfig, FileAccessPolicyPlugin};
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use cordis_plugin_sdk::FiberState;
    use core_contracts::{
        CallContext,
        fs::{FileAccessPolicy, FsErrorCode, FsWriteIntent},
    };
    use core_services::base::FileSystemService;
    use std::{path::Path, time::Instant};

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let outside = temp.path().join("outside.txt");
    std::fs::write(&outside, "outside").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mount = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::sandboxed(&workspace),
        )
        .await
        .unwrap();
    assert_eq!(mount.fiber().state().state, FiberState::Pending);
    assert!(ctx.lookup_service::<FileSystemService>().is_err());

    let mut config = FileAccessPolicyConfig::default();
    config.workspaces.insert(
        "work".into(),
        FileAccessPolicy::workspace_write([workspace.clone()]),
    );
    let authority = ctx.plugin(FileAccessPolicyPlugin, config).await.unwrap();
    assert_eq!(
        mount.fiber().settle().await.unwrap().state,
        FiberState::Active
    );
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "user".into(),
    );
    call.session_id = Some("session".into());
    let signal = call.cancellation_token.clone();
    let inside = fs
        .resolve(Path::new("note.txt"), None, &signal)
        .await
        .unwrap();
    assert_eq!(
        fs.write_text(
            &inside,
            "content",
            FsWriteIntent::CreateIfAbsent,
            Some(&call),
            &signal
        )
        .await
        .unwrap_err()
        .code,
        FsErrorCode::AccessDenied
    );
    call.workspace_id = Some("work".into());
    fs.write_text(
        &inside,
        "content",
        FsWriteIntent::CreateIfAbsent,
        Some(&call),
        &signal,
    )
    .await
    .unwrap();
    let outside = fs.resolve(&outside, None, &signal).await.unwrap();
    assert_eq!(
        fs.write_text(
            &outside,
            "other",
            FsWriteIntent::Unconditional,
            Some(&call),
            &signal
        )
        .await
        .unwrap_err()
        .code,
        FsErrorCode::AccessDenied
    );
    assert_eq!(
        fs.read_text(&outside, &signal).await.unwrap().text,
        "outside"
    );

    authority.dispose().await.unwrap();
    assert_eq!(
        mount.fiber().settle().await.unwrap().state,
        FiberState::Pending
    );
    assert_eq!(
        fs.write_text(
            &inside,
            "other",
            FsWriteIntent::Unconditional,
            Some(&call),
            &signal
        )
        .await
        .unwrap_err()
        .code,
        FsErrorCode::Unavailable
    );
    mount.deactivate().await.unwrap();
}

#[tokio::test]
async fn local_reads_offer_bounded_bytes_stable_listing_and_incremental_utf8() {
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use core_contracts::{
        CancellationToken,
        fs::{FsByteRange, FsErrorCode},
    };
    use core_services::base::FileSystemService;
    use futures_util::TryStreamExt;
    use std::path::Path;

    let workspace = tempfile::tempdir().unwrap();
    let text = format!("{}中\n", "a".repeat(65_535));
    std::fs::write(workspace.path().join("utf8.txt"), &text).unwrap();
    std::fs::write(workspace.path().join("binary.dat"), [1, 0, 3, 4]).unwrap();
    std::fs::create_dir(workspace.path().join("folder")).unwrap();
    std::fs::write(workspace.path().join("folder/child"), b"nested").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mount = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    let signal = CancellationToken::new();
    let binary = fs
        .resolve(Path::new("binary.dat"), None, &signal)
        .await
        .unwrap();
    assert_eq!(
        fs.read_text(&binary, &signal).await.unwrap_err().code,
        FsErrorCode::NotText
    );
    assert_eq!(
        fs.read_bytes(&binary, 2, &signal).await.unwrap_err().code,
        FsErrorCode::TooLarge
    );
    assert_eq!(
        fs.read_bytes(&binary, 4, &signal).await.unwrap(),
        [1, 0, 3, 4]
    );
    assert_eq!(
        fs.read_byte_range(
            &binary,
            FsByteRange {
                offset: 1,
                length: 2
            },
            &signal
        )
        .await
        .unwrap(),
        [0, 3]
    );
    assert!(
        fs.read_byte_range(
            &binary,
            FsByteRange {
                offset: 8,
                length: 2
            },
            &signal
        )
        .await
        .unwrap()
        .is_empty()
    );
    let directory = fs.resolve(workspace.path(), None, &signal).await.unwrap();
    let entries = fs.list_dir(&directory, &signal).await.unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.name.to_str().unwrap())
            .collect::<Vec<_>>(),
        ["binary.dat", "folder", "utf8.txt"]
    );
    let utf8 = fs
        .resolve(Path::new("utf8.txt"), None, &signal)
        .await
        .unwrap();
    let chunks: Vec<String> = fs
        .stream_text(&utf8, &signal)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(chunks.len() > 1);
    assert_eq!(chunks.concat(), text);
    mount.deactivate().await.unwrap();
}
