//! 直接装配原生产物插件，覆盖代次退役和实际写入租约。

use super::*;
use crate::v1::effects::{ArtifactPlugin, ArtifactPluginConfig, EffectLedgerPlugin};
use authorization_and_approval_contracts::services::GatewaySource;
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityGateway, PolicyPlugin};
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_plugin_sdk::{FiberHandle, PreparedPlugin, Runtime};
use std::time::Instant;
use std::{path::Path, sync::Weak};
use tokio::{runtime::Handle, time::timeout};
use tool_execution_contracts::services::ArtifactGateway;

async fn mounted_artifact(
    data: &Path,
) -> (
    Runtime,
    FiberHandle,
    FiberHandle,
    FiberHandle,
    Arc<ArtifactGateway>,
    Weak<ArtifactRuntime>,
) {
    codeagent_plugin_session_management::storage::create_private_managed_directory(data).unwrap();
    let instance_lock = Arc::new(lock_data_dir(data).unwrap());
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let store = SqliteStore::open_in_memory().unwrap();
    let persistence = context
        .spawn(PreparedPlugin::prepare(EffectLedgerPlugin, Arc::new(store)).unwrap())
        .await
        .unwrap();
    assert!(context.reflect().get::<SqliteStore>(ServiceVisibility::Published).ok().flatten().is_err());
    let gateway = Arc::new(Mutex::new(CapabilityGateway::default()));
    gateway
        .lock()
        .unwrap()
        .register_permissions(PLUGIN_ID, BTreeSet::from([PERMISSION.to_owned()]));
    let policy = context
        .spawn(PreparedPlugin::prepare(PolicyPlugin::default(), gateway.clone()).unwrap())
        .await
        .unwrap();
    let capture = Arc::new(Mutex::new(None));
    let config = ArtifactPluginConfig {
        expected_policy: gateway.gateway_source().unwrap(),
        telemetry: None,
        files: codeagent_plugin_session_management::storage::open_artifact_files(data).unwrap(),
        permissions: BTreeSet::from([PERMISSION.to_owned()]),
        worker: None,
        instance_lock,
        capture: Some(capture.clone()),
    };
    let artifact = context
        .spawn(PreparedPlugin::prepare(ArtifactPlugin, config).unwrap())
        .await
        .unwrap();
    let gateway = context.reflect().get::<ArtifactGateway>(ServiceVisibility::Published).ok().flatten().unwrap();
    (
        runtime,
        persistence,
        policy,
        artifact,
        gateway,
        capture.lock().unwrap().as_ref().unwrap().clone(),
    )
}

fn artifact_call() -> (TextToolCall, CallContext) {
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "subject".into(),
    );
    context.workspace_id = Some("workspace".into());
    context.session_id = Some("session".into());
    context.turn_id = Some("turn".into());
    let call = TextToolCall {
        call_id: "call".to_owned(),
        operation: TextOperation::SaveArtifact,
        text: "已批准内容".to_owned(),
    };
    (call, context)
}

#[tokio::test]
async fn retired_artifact_generation_rejects_new_work_and_drains_admitted_writes() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private");
    let (runtime, persistence, policy, fiber, gateway, private) = mounted_artifact(&data).await;
    let (call, context) = artifact_call();
    assert!(gateway.approval_capability(&call, &context).is_some());

    let writer = private.upgrade().unwrap();
    let lease = writer.admit().unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let blocking = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let _writer = writer;
        wait.recv().unwrap();
    });
    let stop = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    let artifact = private.upgrade().unwrap();
    let observed = timeout(Duration::from_secs(2), artifact.generation.cancelled()).await;
    let waiting_for_write = !stop.is_finished();
    let capability_after_retirement = gateway.approval_capability(&call, &context);
    let admission_after_retirement = artifact.admit();
    let dispatch_after_retirement = gateway
        .invoke_for_turn(
            &call,
            Some(&ApprovalId::from("prior")),
            context,
            1,
            Budget::new(1, 1),
        )
        .await;
    drop(artifact);
    drop(gateway);
    let lock_held_while_draining = lock_data_dir(&data).is_err();
    release.send(()).unwrap();

    observed.unwrap();
    assert!(lock_held_while_draining);
    assert!(waiting_for_write);
    assert!(capability_after_retirement.is_none());
    assert!(matches!(
        admission_after_retirement,
        Err(ErrorCategory::Cancelled)
    ));
    assert!(matches!(
        dispatch_after_retirement,
        Ok(TextToolOutcome::Denied)
    ));
    blocking.await.unwrap();
    assert!(stop.await.unwrap().cleanup_failures.is_empty());
    assert!(lock_data_dir(&data).is_ok());
    assert!(
        runtime
            .context()
            .reflect().get::<ArtifactGateway>(ServiceVisibility::Published).ok().flatten()
            .is_err()
    );
    policy.dispose().await.unwrap();
    persistence.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn artifact_plugin_cleanup_does_not_extend_an_expired_product_drain() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, persistence, policy, fiber, gateway, private) =
        mounted_artifact(&directory.path().join("private")).await;
    let activity = private.upgrade().unwrap();
    let writer = activity.admit().unwrap();
    assert_eq!(
        gateway
            .close_and_drain(Duration::ZERO)
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
    let disposed = timeout(Duration::from_millis(500), fiber.dispose()).await;
    drop(writer);

    let report = disposed.expect("Fiber 清理须复用既有排空截止点").unwrap();
    assert_eq!(report.cleanup_failures.len(), 1);
    assert!(
        runtime
            .context()
            .reflect().get::<ArtifactGateway>(ServiceVisibility::Published).ok().flatten()
            .is_err()
    );
    policy.dispose().await.unwrap();
    persistence.dispose().await.unwrap();
}

#[tokio::test]
async fn retire_and_rebind_auth_dependency_never_reopens_old_artifact_gateway() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, persistence, policy, fiber, original, _private) =
        mounted_artifact(&directory.path().join("private")).await;
    let (call, context) = artifact_call();
    assert!(original.approval_capability(&call, &context).is_some());

    policy.restart().await.unwrap();
    assert_eq!(
        fiber.ready().await.unwrap().state,
        cordis_plugin_sdk::FiberState::Active
    );

    let rebound = runtime
        .context()
        .reflect().get::<ArtifactGateway>(ServiceVisibility::Published).ok().flatten()
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &rebound));
    assert!(original.approval_capability(&call, &context).is_none());
    assert!(rebound.approval_capability(&call, &context).is_some());
    fiber.dispose().await.unwrap();
    policy.dispose().await.unwrap();
    persistence.dispose().await.unwrap();
}

#[tokio::test]
async fn ledger_retirement_rejects_new_approvals_and_dispatch_without_sqlite_service() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private");
    let (runtime, ledger, policy, fiber, gateway, _private) = mounted_artifact(&data).await;
    let (call, context) = artifact_call();
    assert!(gateway.approval_capability(&call, &context).is_some());
    assert!(matches!(
        gateway
            .invoke_for_turn(&call, None, context.clone(), 1, Budget::new(1, 1))
            .await,
        Ok(TextToolOutcome::ApprovalRequired(_))
    ));

    ledger.dispose().await.unwrap();
    assert!(gateway.approval_capability(&call, &context).is_none());
    for approval in [None, Some(ApprovalId::from("prior"))] {
        let result = gateway
            .invoke_for_turn(
                &call,
                approval.as_ref(),
                context.clone(),
                1,
                Budget::new(1, 1),
            )
            .await;
        assert!(matches!(result, Ok(TextToolOutcome::Denied)));
    }
    assert!(data.join("artifacts").read_dir().unwrap().next().is_none());
    assert!(
        runtime
            .context()
            .reflect().get::<ArtifactGateway>(ServiceVisibility::Published).ok().flatten()
            .is_err()
    );
    fiber.dispose().await.unwrap();
    policy.dispose().await.unwrap();
}

fn lock_data_dir(data: &Path) -> io::Result<File> {
    std::fs::create_dir_all(data)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data.join("service.lock"))?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}
