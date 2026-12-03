//! 权限判断的行为测试：内置模式下的判断结果、只依赖权限插件时的行为，以及必需检查项缺失时的错误。
pub mod support;
use codeagent_plugin_permission::contracts::permission::DecisionVote::*;
use support::permission_evaluate::*;

/// SDV for decisions with the built-in rule check only.
/// # Brief
/// A custom mode returns its own vote regardless of the rule result.
#[tokio::test]
async fn sdv_no_rule_dependency() {
    for (vote, expected) in [
        (Allow, "allow"),
        (Deny, "deny"),
        (Ask, "ask"),
        (Abstain, "ask"),
    ] {
        let runtime = runtime();
        let root = runtime.context();
        let mode = mount_mode(&root, "custom", "v1", vote).await;
        let permission = mount_permission(&root, vec![]).await;
        open(&root, "custom").await;
        assert_eq!(code(evaluate(&root).await.unwrap()), expected);
        permission.dispose().await.unwrap();
        mode.dispose().await.unwrap();
    }
}

/// SDV for a mode that only looks at the tool name.
/// # Brief
/// The mode ignores input parsing and the rule result.
#[tokio::test]
async fn sdv_name_only_mode() {
    let runtime = runtime();
    let root = runtime.context();
    let mode = mount_mode(&root, "name-only", "v1", Allow).await;
    let permission = mount_permission(&root, vec![]).await;
    open(&root, "name-only").await;
    assert_eq!(code(evaluate(&root).await.unwrap()), "allow");
    permission.dispose().await.unwrap();
    mode.dispose().await.unwrap();
}

/// SDV for permission-owned Ask without approval state.
/// # Brief
/// The permission plugin returns Ask without any approval plugin installed.
#[tokio::test]
async fn sdv_permission_ask_only() {
    let runtime = runtime();
    let root = runtime.context();
    let mode = mount_mode(&root, "ask", "v1", Ask).await;
    let permission = mount_permission(&root, vec![]).await;
    open(&root, "ask").await;
    assert_eq!(code(evaluate(&root).await.unwrap()), "ask");
    assert!(
        root.get::<codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService>()
            .is_err()
    );
    permission.dispose().await.unwrap();
    mode.dispose().await.unwrap();
}

/// SDV for a configured check that is missing.
/// # Brief
/// A required check is absent and cannot be silently omitted.
#[tokio::test]
async fn sdv_policy_unavailable() {
    let runtime = runtime();
    let root = runtime.context();
    let mode = mount_mode(&root, "m", "v1", Allow).await;
    let permission = mount_permission(&root, vec![]).await;
    open(&root, "m").await;
    assert!(matches!(
        evaluate_with_config(
            &root,
            codeagent_plugin_permission::PermissionConfig {
                required_policies: vec!["missing".into()],
                ..Default::default()
            },
        )
        .await,
        Err(
            codeagent_plugin_permission::contracts::permission::PermissionError::PolicyUnavailable(
                _
            )
        )
    ));
    permission.dispose().await.unwrap();
    mode.dispose().await.unwrap();
}
