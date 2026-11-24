//! 直接装配原生产物插件，覆盖代次退役和实际写入租约。

use super::*;
use crate::{
    service::critical_policy::{PolicyPlugin, PolicyService},
    side_effects::EffectLedgerPlugin,
};
use agent_storage_sqlite::SqliteStore;
use cordis_kernel::{FiberHandle, PreparedPlugin, Runtime};
use std::time::Instant;
use tokio::{runtime::Handle, time::timeout};

async fn mounted_artifact(
    data: &Path,
) -> (
    Runtime,
    FiberHandle,
    FiberHandle,
    FiberHandle,
    Arc<ArtifactGateway>,
) {
    agent_storage_sqlite::create_private_managed_directory(data).unwrap();
    let instance_lock = Arc::new(crate::service::lock_data_dir(data).unwrap());
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let store = SqliteStore::open_in_memory().unwrap();
    let persistence = context
        .spawn(PreparedPlugin::prepare(EffectLedgerPlugin, Arc::new(store)).unwrap())
        .await
        .unwrap();
    assert!(context.try_service::<SqliteStore>().is_err());
    let mut state = ServerState::default();
    let policy = context
        .spawn(
            PreparedPlugin::prepare(PolicyPlugin::default(), state.capability_gateway.clone())
                .unwrap(),
        )
        .await
        .unwrap();
    state
        .bind_policy(context.try_service::<PolicyService>().unwrap())
        .unwrap();
    let prepared = PreparedArtifactGateway::open(&state, data, instance_lock).unwrap();
    let config = prepared.attach(state, None).unwrap();
    let artifact = context
        .spawn(PreparedPlugin::prepare(ArtifactPlugin, config).unwrap())
        .await
        .unwrap();
    let gateway = context.try_service::<ArtifactGateway>().unwrap();
    (runtime, persistence, policy, artifact, gateway)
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
    let (runtime, persistence, policy, fiber, gateway) = mounted_artifact(&data).await;
    let (call, context) = artifact_call();
    assert!(gateway.approval_capability(&call, &context).is_some());

    let writer = gateway.0.as_ref().unwrap().clone();
    let lease = writer.admit().unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let blocking = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let _writer = writer;
        wait.recv().unwrap();
    });
    let stop = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    let artifact = gateway.0.as_ref().unwrap();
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
    drop(gateway);
    let lock_held_while_draining = crate::service::lock_data_dir(&data).is_err();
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
    assert!(crate::service::lock_data_dir(&data).is_ok());
    assert!(runtime.context().try_service::<ArtifactGateway>().is_err());
    policy.dispose().await.unwrap();
    persistence.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn artifact_plugin_cleanup_does_not_extend_an_expired_product_drain() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, persistence, policy, fiber, gateway) =
        mounted_artifact(&directory.path().join("private")).await;
    let activity = gateway.0.as_ref().unwrap();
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
    assert!(runtime.context().try_service::<ArtifactGateway>().is_err());
    policy.dispose().await.unwrap();
    persistence.dispose().await.unwrap();
}

#[tokio::test]
async fn retire_and_rebind_auth_dependency_never_reopens_old_artifact_gateway() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, persistence, policy, fiber, original) =
        mounted_artifact(&directory.path().join("private")).await;
    let (call, context) = artifact_call();
    assert!(original.approval_capability(&call, &context).is_some());

    policy.restart().await.unwrap();
    assert_eq!(
        fiber.ready().await.unwrap().state,
        cordis_kernel::FiberState::Active
    );

    let rebound = runtime.context().try_service::<ArtifactGateway>().unwrap();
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
    let (runtime, ledger, policy, fiber, gateway) = mounted_artifact(&data).await;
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
    assert!(runtime.context().try_service::<ArtifactGateway>().is_err());
    fiber.dispose().await.unwrap();
    policy.dispose().await.unwrap();
}
