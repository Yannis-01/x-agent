use crate::support::permission_evaluate::*;
use codeagent_plugin_permission::contracts::permission::DecisionVote;

/// SDV for independent permission capability.
/// # Brief
/// 会话服务独立挂载，内部编排器可判断；TODO(权限接入验收)：不代表真实上游事件已接入。
#[tokio::test]
async fn sdv_permission_independent() {
    for (vote, want) in [
        (DecisionVote::Allow, "allow"),
        (DecisionVote::Deny, "deny"),
        (DecisionVote::Ask, "ask"),
    ] {
        let runtime = runtime();
        let root = runtime.context();
        let mode = mount_mode(&root, "custom", "v1", vote).await;
        let owner = mount_permission(&root, vec![]).await;
        open(&root, "custom").await;
        assert_eq!(code(evaluate(&root).await.unwrap()), want);
        owner.dispose().await.unwrap();
        mode.dispose().await.unwrap();
    }
}

/// SDV：未确认的上游事件不能被插件当作正式入口接管。
/// # Brief
/// 挂载真实插件后发起候选事件，确认仍落到调用方的未接入错误。
#[tokio::test]
async fn sdv_permission_event_pending() {
    use codeagent_plugin_permission::contracts::permission::PermissionError;
    use codeagent_plugin_permission::contracts::services::permission::events::PermissionCheck;

    let runtime = runtime();
    let root = runtime.context();
    let mode = mount_mode(&root, "custom", "v1", DecisionVote::Allow).await;
    let owner = mount_permission(&root, vec![]).await;
    open(&root, "custom").await;
    let result = root
        .waterfall::<PermissionCheck, _, _>(call(), |_| async {
            Ok(Err(PermissionError::InvalidRequest(
                "upstream permission event is not connected".into(),
            )))
        })
        .await
        .unwrap();
    assert!(matches!(
        result,
        Err(PermissionError::InvalidRequest(message))
            if message == "upstream permission event is not connected"
    ));
    owner.dispose().await.unwrap();
    mode.dispose().await.unwrap();
}
