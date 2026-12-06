//! 权限插件经共享契约发布的会话权限模式切换端口。

pub mod support;

use codeagent_plugin_permission::contracts::permission::ManageSessionPermissionMode;
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use permission_contracts::{
    SessionModeSwitch, SessionModeSwitchError, SessionPermissionModeSwitchService,
    SwitchSessionPermissionMode,
};
use support::permission_evaluate::scope;

fn switch(mode: &str) -> SessionModeSwitch {
    let scope = scope();
    SessionModeSwitch {
        subject: scope.subject,
        workspace: scope.workspace,
        session: scope.session,
        mode: mode.to_owned(),
    }
}

async fn current_mode(root: &cordis_plugin_sdk::Context) -> String {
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
async fn the_switch_port_changes_the_session_mode_and_returns_the_effective_mode() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission(&root, Vec::new()).await;
    let service = root
        .get::<SessionPermissionModeSwitchService>()
        .expect("the permission plugin publishes the switch service");

    let effective = service
        .call_async(move |s, _| {
            let switch = switch("plan");
            async move { s.switch_session_permission_mode(switch).await }
        })
        .await
        .unwrap()
        .unwrap();

    assert_eq!(effective, "plan");
    assert_eq!(current_mode(&root).await, "plan");
}

#[tokio::test]
async fn the_switch_port_reports_a_mode_that_cannot_be_applied() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    support::permission_evaluate::mount_permission(&root, Vec::new()).await;
    support::permission_evaluate::open(&root, "default").await;
    let service = root.get::<SessionPermissionModeSwitchService>().unwrap();

    let result = service
        .call_async(move |s, _| {
            let switch = switch("no-such-mode");
            async move { s.switch_session_permission_mode(switch).await }
        })
        .await
        .unwrap();

    assert!(
        matches!(result, Err(SessionModeSwitchError::Rejected(_))),
        "{result:?}"
    );
    assert_eq!(current_mode(&root).await, "default");
}
