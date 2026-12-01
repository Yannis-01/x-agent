use codeagent_plugin_core_primitives::{CorePrimitivesPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use core_services::CorePrimitivesService;
use std::time::Duration;
#[tokio::test]
async fn scope_retirement_rejects_new_mounts_and_drains_an_admitted_mount() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, CorePrimitivesPlugin, Default::default())
        .await
        .unwrap();
    let service = ctx.lookup_service::<CorePrimitivesService>().unwrap();
    let admitted = service.admit_mount().unwrap();
    let retirement = activation.deactivate();
    tokio::pin!(retirement);
    tokio::select! { result=&mut retirement=>panic!("accepted mount was not drained: {result:?}"),()=tokio::time::sleep(Duration::from_millis(20))=>{} }
    assert!(!service.is_active());
    assert!(service.admit_mount().is_none());
    drop(admitted);
    assert!(retirement.await.unwrap().cleanup_failures.is_empty());
    assert!(ctx.lookup_service::<CorePrimitivesService>().is_err());
}

#[tokio::test]
async fn a_consumer_can_resolve_and_read_through_the_filesystem_service() {
    use codeagent_plugin_core_primitives::{FileSystemConfig, FileSystemPlugin};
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
    use codeagent_plugin_core_primitives::{FileSystemConfig, FileSystemPlugin};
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
    use codeagent_plugin_core_primitives::{FileSystemConfig, FileSystemPlugin};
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
    use codeagent_plugin_core_primitives::{FileSystemConfig, FileSystemPlugin};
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
    use codeagent_plugin_authorization_and_approval::{
        FileAccessPolicyConfig, FileAccessPolicyPlugin,
    };
    use codeagent_plugin_core_primitives::{FileSystemConfig, FileSystemPlugin};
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
async fn a_session_must_observe_the_file_before_edit_and_reread_after_session_end() {
    use codeagent_plugin_authorization_and_approval::{
        FileAccessPolicyConfig, FileAccessPolicyPlugin,
    };
    use codeagent_plugin_core_primitives::{
        FileSystemConfig, FileSystemPlugin, FsObservationPolicyPlugin,
    };
    use codeagent_plugin_tool_execution::FileSystemClient;
    use core_contracts::{
        CallContext,
        fs::{FileAccessPolicy, FsErrorCode, FsLiteralEdit},
    };
    use std::{path::Path, time::Instant};

    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("note.txt"), "before").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let authority = ctx
        .plugin(
            FileAccessPolicyPlugin,
            FileAccessPolicyConfig {
                default: FileAccessPolicy::workspace_write([workspace.path().to_owned()]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let provider = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::sandboxed(workspace.path()),
        )
        .await
        .unwrap();
    let client = FileSystemClient::new(ctx.clone(), true);
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "user".into(),
    );
    context.session_id = Some("session".into());
    let path = Path::new("note.txt");
    let edit = FsLiteralEdit {
        old_string: "before".into(),
        new_string: "after".into(),
        replace_all: false,
    };
    assert_eq!(
        client
            .edit(path, None, &edit, &context)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::Unavailable
    );

    let observation = Factory
        .activate(&ctx, FsObservationPolicyPlugin, Default::default())
        .await
        .unwrap();
    assert_eq!(
        client
            .edit(path, None, &edit, &context)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );
    assert_eq!(
        client.read(path, None, &context).await.unwrap().text,
        "before"
    );
    let mut other = context.clone();
    other.session_id = Some("other".into());
    assert_eq!(
        client
            .edit(path, None, &edit, &other)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );
    assert_eq!(
        client
            .edit(path, None, &edit, &context)
            .await
            .unwrap()
            .after,
        "after"
    );
    client
        .session_ended(context.session_id.clone().unwrap())
        .unwrap();
    assert_eq!(
        client
            .write(path, None, "new", &context)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join(path)).unwrap(),
        "after"
    );
    observation.deactivate().await.unwrap();
    assert_eq!(
        client
            .write(path, None, "new", &context)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::Unavailable
    );
    let disabled = FileSystemClient::new(ctx.clone(), false);
    disabled
        .write(path, None, "explicit", &context)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(workspace.path().join(path)).unwrap(),
        "explicit"
    );
    provider.deactivate().await.unwrap();
    authority.dispose().await.unwrap();
}

#[tokio::test]
async fn late_results_neither_resurrect_an_ended_session_nor_replace_newer_observations() {
    use codeagent_plugin_core_primitives::{
        FileSystemConfig, FileSystemPlugin, FsObservationPolicyPlugin,
    };
    use codeagent_plugin_tool_execution::FileSystemClient;
    use core_contracts::{
        CallContext,
        fs::{
            FsError, FsErrorCode, FsLiteralEdit, FsMutationOwner, FsObservation, FsVersion,
            FsWriteIntent,
        },
    };
    use core_services::base::{
        FileSystemService, FsIntentArgs, FsObservedArgs, FsObservedEvent, FsWriteIntentEvent,
    };
    use std::{path::Path, time::Instant};

    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("note.txt"), "content").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let provider = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let observations = Factory
        .activate(&ctx, FsObservationPolicyPlugin, Default::default())
        .await
        .unwrap();
    let client = FileSystemClient::new(ctx.clone(), true);
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "user".into(),
    );
    context.session_id = Some("session".into());
    let signal = context.cancellation_token.clone();
    let fs = ctx.lookup_service::<FileSystemService>().unwrap();
    let target = fs
        .resolve(Path::new("note.txt"), None, &signal)
        .await
        .unwrap();
    let owner = FsMutationOwner::from_call(&context);
    let record = |started_at: Instant, completed_at: Instant, version: &str| {
        ctx.emit::<FsObservedEvent>(FsObservedArgs {
            target: target.clone(),
            owner: owner.clone(),
            observation: Some(FsObservation::Present {
                version: FsVersion::new(version),
            }),
            started_at,
            completed_at,
        })
        .unwrap();
    };
    let intent = || async {
        ctx.waterfall::<FsWriteIntentEvent, _, _>(
            FsIntentArgs {
                target: target.clone(),
                owner: owner.clone(),
            },
            |_| std::future::ready(Ok(Err(FsError::new(FsErrorCode::Unavailable, "no policy")))),
        )
        .await
        .unwrap()
        .unwrap()
    };
    let path = Path::new("note.txt");
    let edit = FsLiteralEdit {
        old_string: "content".into(),
        new_string: "changed".into(),
        replace_all: false,
    };

    // A result that started before the session ended arrives after the cleanup.
    let started = Instant::now();
    client
        .session_ended(context.session_id.clone().unwrap())
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
    record(started, Instant::now(), "v1");
    assert_eq!(
        client
            .edit(path, None, &edit, &context)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );

    // A result that started after the end is accepted.
    record(Instant::now(), Instant::now(), "v1");
    assert_eq!(
        intent().await,
        FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("v1")
        }
    );

    // A newer result is recorded, then an older one arrives late.
    let older = Instant::now();
    tokio::time::sleep(Duration::from_millis(2)).await;
    record(Instant::now(), Instant::now(), "v2");
    record(Instant::now(), older, "v1");
    assert_eq!(
        intent().await,
        FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("v2")
        }
    );
    observations.deactivate().await.unwrap();
    provider.deactivate().await.unwrap();
}

#[tokio::test]
async fn local_reads_offer_bounded_bytes_stable_listing_and_incremental_utf8() {
    use codeagent_plugin_core_primitives::{FileSystemConfig, FileSystemPlugin};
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

#[tokio::test]
async fn observations_expire_after_eviction_or_a_file_change() {
    use codeagent_plugin_core_primitives::{
        FileSystemConfig, FileSystemPlugin, FsObservationPolicyConfig, FsObservationPolicyPlugin,
    };
    use codeagent_plugin_tool_execution::FileSystemClient;
    use core_contracts::{
        CallContext,
        fs::{FsErrorCode, FsLiteralEdit},
    };
    use std::{path::Path, time::Instant};

    let workspace = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let filesystem = Factory
        .activate(
            &ctx,
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let observations = Factory
        .activate(
            &ctx,
            FsObservationPolicyPlugin,
            FsObservationPolicyConfig {
                max_sessions: 1,
                max_observed_targets_per_session: 16,
            },
        )
        .await
        .unwrap();
    let files = FileSystemClient::new(ctx, true);
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    call.session_id = Some("session".into());

    for index in 0..=16 {
        let name = index.to_string();
        std::fs::write(workspace.path().join(&name), "original").unwrap();
        files.read(Path::new(&name), None, &call).await.unwrap();
    }
    let edit = FsLiteralEdit {
        old_string: "original".into(),
        new_string: "changed".into(),
        replace_all: false,
    };
    assert_eq!(
        files
            .edit(Path::new("0"), None, &edit, &call)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );
    std::fs::write(workspace.path().join("16"), "external change").unwrap();
    assert_eq!(
        files
            .edit(Path::new("16"), None, &edit, &call)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::StaleVersion
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("16")).unwrap(),
        "external change"
    );

    let mut other = call.clone();
    other.session_id = Some("other".into());
    files.read(Path::new("15"), None, &other).await.unwrap();
    assert_eq!(
        files
            .edit(Path::new("15"), None, &edit, &call)
            .await
            .unwrap_err()
            .code,
        FsErrorCode::NotObserved
    );
    observations.deactivate().await.unwrap();
    filesystem.deactivate().await.unwrap();
}
