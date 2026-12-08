pub mod support;
use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::services::permission::{
    CordisGetPermissionMode, SessionPermissionModeService,
};
use serde_json::Value;
use std::sync::Arc;
use support::permission_evaluate::*;

/// SDV for live mode discovery.
/// # Brief
/// New modes appear without changing the selected session mode.
#[tokio::test]
async fn sdv_register_mode_live() {
    let runtime = runtime();
    let root = runtime.context();
    let a = mount_mode(&root, "a", "v1", DecisionVote::Allow).await;
    let p = mount_permission(&root, vec![]).await;
    open(&root, "a").await;
    let b = mount_mode(&root, "b", "v1", DecisionVote::Deny).await;
    assert_eq!(
        CordisGetPermissionMode(root.clone())
            .get_permission_modes()
            .await
            .unwrap()
            .len(),
        // 六种内置模式加上这里挂载的两种模式。
        8
    );
    let current = root
        .get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move { s.get_session_permission_mode(session()).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.binding.mode_id, "a");
    p.dispose().await.unwrap();
    b.dispose().await.unwrap();
    a.dispose().await.unwrap();
}

/// SDV for selecting an additional custom strategy.
/// # Brief
/// Select a dynamically added mode and observe its own vote.
#[tokio::test]
async fn sdv_custom_mode_live() {
    let runtime = runtime();
    let root = runtime.context();
    let a = mount_mode(&root, "a", "v1", DecisionVote::Allow).await;
    let p = mount_permission(&root, vec![]).await;
    open(&root, "a").await;
    let b = mount_mode(&root, "customer-review", "v1", DecisionVote::Deny).await;
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move {
            s.set_session_permission_mode(ModeSelection::new(session(), "customer-review"))
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(code(evaluate(&root).await.unwrap()), "deny");
    p.dispose().await.unwrap();
    b.dispose().await.unwrap();
    a.dispose().await.unwrap();
}

/// SDV for unavailable selected modes and explicit recovery.
/// # Brief
/// Removing a mode cannot silently choose another one.
#[tokio::test]
async fn sdv_remove_selected_mode() {
    let runtime = runtime();
    let root = runtime.context();
    let a = mount_mode(&root, "a", "v1", DecisionVote::Allow).await;
    let b = mount_mode(&root, "b", "v1", DecisionVote::Deny).await;
    let p = mount_permission(&root, vec![]).await;
    open(&root, "a").await;
    a.dispose().await.unwrap();
    assert!(matches!(
        evaluate(&root).await,
        Err(PermissionError::ModeUnavailable(_))
    ));
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move {
            s.set_session_permission_mode(ModeSelection::new(session(), "b"))
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(code(evaluate(&root).await.unwrap()), "deny");
    p.dispose().await.unwrap();
    b.dispose().await.unwrap();
}

/// SDV for business-state format compatibility.
/// # Brief
/// A new implementation must not reinterpret an existing incompatible state.
#[tokio::test]
async fn sdv_mode_state_incompatible() {
    let runtime = runtime();
    let root = runtime.context();
    let a = mount_mode(&root, "a", "v1", DecisionVote::Allow).await;
    let p = mount_permission(&root, vec![]).await;
    open(&root, "a").await;
    a.dispose().await.unwrap();
    let b = mount_mode(&root, "a", "v2", DecisionVote::Allow).await;
    assert_eq!(
        evaluate(&root).await,
        Err(PermissionError::ModeStateIncompatible)
    );
    p.dispose().await.unwrap();
    b.dispose().await.unwrap();
}
// 写操作按顺序提交后不再需要同时进入，保留这个模式用于验证带版本的切换冲突。
struct GatedMode;
impl PermissionMode for GatedMode {
    fn descriptor(&self) -> ModeDescriptor {
        ModeDescriptor {
            mode_id: "gated".into(),
            state_schema: "v1".into(),
        }
    }
    fn is_available<'a>(&'a self, _: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn evaluate_permission_mode<'a>(
        &'a self,
        _: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async {
            Ok(VoteWithReason {
                vote: DecisionVote::Ask,
                reason: "gated".into(),
            })
        })
    }
    fn on_enter<'a>(&'a self, _: &'a ModeTransition, _: Value) -> PermissionFuture<'a, Value> {
        // 写操作现在按顺序提交：第二个命令在第一个提交后才会检查版本，因此不再需要同时进入。
        Box::pin(async move { Ok(Value::Null) })
    }
    fn on_exit<'a>(&'a self, _: &'a ModeTransition, s: Value) -> PermissionFuture<'a, Value> {
        Box::pin(async move { Ok(s) })
    }
}

/// SDV for competing state transitions.
/// # Brief
/// Both candidates read revision zero before either can commit.
#[tokio::test]
async fn sdv_session_selection_conflict() {
    let runtime = runtime();
    let root = runtime.context();
    let a = mount_mode(&root, "a", "v1", DecisionVote::Allow).await;
    let b = mount_custom(&root, Arc::new(GatedMode)).await;
    let p = mount_permission(&root, vec![]).await;
    open(&root, "a").await;
    let service = root.get::<SessionPermissionModeService>().unwrap();
    let x = service.call_async(|s, _| async move {
        s.set_session_permission_mode(ModeSelection::guarded(session(), "gated", 0, "x"))
            .await
    });
    let y = service.call_async(|s, _| async move {
        s.set_session_permission_mode(ModeSelection::guarded(session(), "gated", 0, "y"))
            .await
    });
    let (x, y) = tokio::join!(x, y);
    let x = x.unwrap();
    let y = y.unwrap();
    assert!(matches!(
        (&x, &y),
        (Ok(_), Err(PermissionError::StateConflict)) | (Err(PermissionError::StateConflict), Ok(_))
    ));
    p.dispose().await.unwrap();
    b.dispose().await.unwrap();
    a.dispose().await.unwrap();
}
