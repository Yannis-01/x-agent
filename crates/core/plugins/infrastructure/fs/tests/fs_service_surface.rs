//! Read-record queries, listener-free freshness and the fence over model-driven writes.

use codeagent_plugin_fs::{
    Factory, FileAccessPolicyConfig, FileAccessPolicyPlugin, FileSystemConfig, FileSystemPlugin,
};
use cordis_plugin_sdk::{FiberState, Runtime};
use core_contracts::{
    CallContext, CancellationToken,
    fs::{FsAccessMode, FsErrorCode, FsMutationOwner},
};
use core_services::base::FileSystemService;
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

struct Mounted {
    runtime: Runtime,
    activation: codeagent_plugin_fs::Activation,
    signal: CancellationToken,
}

async fn mount(config: FileSystemConfig) -> Mounted {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, FileSystemPlugin, config)
        .await
        .unwrap();
    Mounted {
        runtime,
        activation,
        signal: CancellationToken::new(),
    }
}

impl Mounted {
    fn fs(&self) -> Arc<FileSystemService> {
        self.runtime
            .context()
            .lookup_service::<FileSystemService>()
            .unwrap()
    }
}

fn owner(session: &str) -> FsMutationOwner {
    FsMutationOwner {
        session_id: core_contracts::SessionId::new(session),
        subject_id: core_contracts::SubjectId::new("user"),
        workspace_id: None,
    }
}

/// SDV for `probe_read_state` before and after a full read.
/// # Brief
/// No record before the read; a complete view with the content hash afterwards.
#[tokio::test]
async fn sdv_probe_read_state_reports_nothing_before_and_a_complete_view_after_a_read() {
    let root = tempfile::tempdir().unwrap();
    let mounted = mount(FileSystemConfig::local(root.path())).await;
    std::fs::write(root.path().join("note.txt"), "hello\n").unwrap();
    let target = mounted
        .fs()
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();
    let owner = owner("s");
    assert_eq!(mounted.fs().probe_read_state(&owner, &target), None);

    mounted
        .fs()
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();

    let state = mounted
        .fs()
        .probe_read_state(&owner, &target)
        .expect("a read records a baseline");
    assert_eq!(state.range, None);
    assert_eq!(
        state.content_hash,
        <[u8; 32]>::from(Sha256::digest(b"hello\n"))
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for read-before-write without any event listener.
/// # Brief
/// Only the provider is mounted; read then write succeeds and the file changes.
#[tokio::test]
async fn sdv_read_then_write_succeeds_without_any_event_listener() {
    let root = tempfile::tempdir().unwrap();
    let mounted = mount(FileSystemConfig::local(root.path())).await;
    std::fs::write(root.path().join("note.txt"), "old").unwrap();
    let target = mounted
        .fs()
        .resolve(Path::new("note.txt"), None, &mounted.signal)
        .await
        .unwrap();
    let owner = owner("s");

    mounted
        .fs()
        .read_text_for(&owner, &target, &mounted.signal)
        .await
        .unwrap();
    mounted
        .fs()
        .write_text_for(&owner, &target, "new", None, None, &mounted.signal)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(root.path().join("note.txt")).unwrap(),
        "new"
    );
    mounted.activation.deactivate().await.unwrap();
}

async fn fenced(root: &std::path::Path) -> (Mounted, CallContext, cordis_plugin_sdk::FiberHandle) {
    let mounted = mount(FileSystemConfig::sandboxed(root)).await;
    let policy = FileAccessPolicyConfig {
        default: core_contracts::fs::FileAccessPolicy::workspace_write([root.to_path_buf()]),
        ..Default::default()
    };
    let authority = mounted
        .runtime
        .context()
        .plugin(FileAccessPolicyPlugin, policy)
        .await
        .unwrap();
    assert_eq!(
        mounted.activation.fiber().settle().await.unwrap().state,
        FiberState::Active
    );
    assert_eq!(
        mounted.fs().access_mode(),
        Some(FsAccessMode::WorkspaceWrite)
    );
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "user".into(),
    );
    call.session_id = Some("s".into());
    (mounted, call, authority)
}

/// SDV for a model-driven write outside the writable root.
/// # Brief
/// A sandboxed provider with root R denies `write_text_for` to a path outside R
/// and creates nothing.
#[tokio::test]
async fn sdv_fenced_write_for_outside_the_writable_root_is_denied() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (mounted, call, _authority) = fenced(root.path()).await;
    let outside = mounted
        .fs()
        .resolve(&elsewhere.path().join("new.txt"), None, &mounted.signal)
        .await
        .unwrap();
    let owner = owner("s");

    let error = mounted
        .fs()
        .write_text_for(&owner, &outside, "x", None, Some(&call), &mounted.signal)
        .await
        .expect_err("a write outside the root is denied");

    assert_eq!(error.code, FsErrorCode::AccessDenied);
    assert!(!elsewhere.path().join("new.txt").exists());
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a direct edit outside the writable root.
/// # Brief
/// A sandboxed provider with root R denies `direct_edit` on an existing file outside R.
#[tokio::test]
async fn sdv_fenced_direct_edit_outside_the_writable_root_is_denied() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("note.txt"), "keep").unwrap();
    let (mounted, call, _authority) = fenced(root.path()).await;
    let outside = mounted
        .fs()
        .resolve(&elsewhere.path().join("note.txt"), None, &mounted.signal)
        .await
        .unwrap();

    let error = mounted
        .fs()
        .direct_edit(
            &outside,
            &core_contracts::fs::FsLiteralEdit {
                old_string: "keep".into(),
                new_string: "x".into(),
                replace_all: false,
            },
            Some(&call),
            &mounted.signal,
        )
        .await
        .expect_err("a direct edit outside the root is denied");

    assert_eq!(error.code, FsErrorCode::AccessDenied);
    assert_eq!(
        std::fs::read_to_string(elsewhere.path().join("note.txt")).unwrap(),
        "keep"
    );
    mounted.activation.deactivate().await.unwrap();
}
