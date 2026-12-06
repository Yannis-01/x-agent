//! 会话更新里的权限模式字段由权限插件经 `session.update.pre` 处理。

pub mod support;

use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use context_management_contracts::session::service::session_update::SessionUpdatePreEvent;
use context_management_contracts::session::session_update::{
    SessionUpdateDecision, SessionUpdateField, SessionUpdatePayload,
};
use cordis_plugin_sdk::Context;
use serde_json::json;
use support::permission_evaluate::scope;

/// 与会话模块发出的请求同形：权限模式是会话模块不拥有、需要订阅方处理的字段。
fn payload(mode: Option<&str>) -> SessionUpdatePayload {
    let scope = scope();
    SessionUpdatePayload {
        session_id: scope.session.clone().into(),
        subject: scope.subject,
        workspace: scope.workspace,
        fields: mode
            .map(|mode| {
                vec![SessionUpdateField {
                    name: "permission_mode".into(),
                    value: json!(mode),
                }]
            })
            .unwrap_or_default(),
        applied: Default::default(),
    }
}

async fn dispatch(root: &Context, payload: SessionUpdatePayload) -> SessionUpdateDecision {
    root.waterfall::<SessionUpdatePreEvent, _, _>(payload.clone(), |_| async move {
        Ok(SessionUpdateDecision::Allow)
    })
    .await
    .unwrap()
}

async fn current_mode(root: &Context) -> String {
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move { s.get_session_permission_mode(scope()).await })
        .await
        .unwrap()
        .unwrap()
        .binding
        .mode_id
}

#[tokio::test]
async fn permission_mode_is_switched_and_the_effective_mode_is_reported() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission(&root, Vec::new()).await;
    let request = payload(Some("plan"));

    assert_eq!(
        dispatch(&root, request.clone()).await,
        SessionUpdateDecision::Allow
    );

    assert_eq!(
        request.applied.get("permission_mode"),
        Some(json!("plan")),
        "the effective mode must be reported back to the session module"
    );
    assert_eq!(current_mode(&root).await, "plan");
}

#[tokio::test]
async fn an_unknown_mode_is_rejected_and_the_session_keeps_its_mode() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission(&root, Vec::new()).await;
    support::permission_evaluate::open(&root, "default").await;
    let request = payload(Some("no-such-mode"));

    let decision = dispatch(&root, request.clone()).await;

    assert!(
        matches!(decision, SessionUpdateDecision::Reject { .. }),
        "{decision:?}"
    );
    assert_eq!(
        request.applied.get("permission_mode"),
        None,
        "a rejected switch must not be reported as effective"
    );
    assert_eq!(current_mode(&root).await, "default");
}

#[tokio::test]
async fn a_request_without_the_permission_mode_passes_through_unchanged() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission(&root, Vec::new()).await;

    let request = payload(None);
    assert_eq!(
        dispatch(&root, request.clone()).await,
        SessionUpdateDecision::Allow
    );
    assert_eq!(request.applied.get("permission_mode"), None);
}
