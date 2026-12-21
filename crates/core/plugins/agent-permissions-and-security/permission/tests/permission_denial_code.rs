//! 权限拒绝分类码：各拒绝来源在 `PermissionDecision::Deny.code` 里给出稳定标识，
//! 并由 `pre_tool_decision` 原样贯通到 `PreToolDecision::Deny.code`。
pub mod support;
use codeagent_plugin_permission::contracts::permission::{
    DecisionVote, Evaluation, PermissionDecision, PermissionError, PermissionFuture,
};
use codeagent_plugin_permission::contracts::permission_rules::{PermissionRuleSource, RuleSpec};
use codeagent_plugin_permission::{
    PermissionConfig,
    permission_evaluate::handle_tool_execute_before::pre_tool_decision,
    permission_modes::{AutoClassifier, AutoClassify},
};
use serde_json::json;
use std::sync::Arc;
use support::permission_evaluate::*;
use tool_execution_contracts::PreToolDecision;

const WORKSPACE: &str = "/work/project";

fn config() -> PermissionConfig {
    PermissionConfig {
        default_working_directory: Some(std::path::PathBuf::from(WORKSPACE)),
        ..PermissionConfig::default()
    }
}

fn tool_rule(id: &str, name: &str, behavior: DecisionVote) -> RuleSpec {
    RuleSpec {
        id: id.into(),
        matcher_id: "tool_name_equals".into(),
        behavior,
        parameters: json!({ "name": name }),
        source: PermissionRuleSource::LocalSettings,
    }
}

struct Scripted(AutoClassify);
impl AutoClassifier for Scripted {
    fn classify<'a>(&'a self, _: &'a Evaluation) -> PermissionFuture<'a, AutoClassify> {
        Box::pin(async move { Ok(self.0) })
    }
}

async fn mounted_with(
    config: PermissionConfig,
    classifier: Option<AutoClassify>,
) -> (cordis_plugin_sdk::Runtime, cordis_plugin_sdk::FiberHandle) {
    let runtime = runtime();
    let config = match classifier {
        Some(verdict) => PermissionConfig {
            auto_classifier: Some(Arc::new(Scripted(verdict)) as Arc<dyn AutoClassifier>),
            ..config
        },
        None => config,
    };
    let handle = mount_permission_with(&runtime.context(), config.clone()).await;
    add_rules(
        &runtime.context(),
        WORKSPACE,
        vec![tool_rule("deny", "deny-tool", DecisionVote::Deny)],
    )
    .await;
    (runtime, handle)
}

fn denial_code(result: &Result<PermissionDecision, PermissionError>) -> Option<String> {
    match result {
        Ok(PermissionDecision::Deny { code, .. }) => code.clone(),
        _ => None,
    }
}

/// 规则拒绝的分类码是 `rule_denied`，并且贯通到执行前决定。
#[tokio::test]
async fn rule_denial_carries_its_code_through_to_the_pre_tool_decision() {
    let (runtime, plugin) = mounted_with(config(), None).await;
    let root = runtime.context();
    let decision = evaluate_request(&root, config(), request("deny-tool", json!({}))).await;
    assert_eq!(denial_code(&decision).as_deref(), Some("rule_denied"));
    let PreToolDecision::Deny { code, .. } = pre_tool_decision(&decision.unwrap()) else {
        panic!("a rule denial must deny the tool call")
    };
    assert_eq!(code.as_deref(), Some("rule_denied"));
    plugin.dispose().await.unwrap();
}

/// auto 模式分类器判定拒绝时分类码是 `auto_classifier_denied`。
#[tokio::test]
async fn auto_classifier_denial_is_classified() {
    let (runtime, plugin) = mounted_with(config(), Some(AutoClassify::Deny)).await;
    let root = runtime.context();
    set_mode(&root, "auto").await;
    let decision = evaluate_request(
        &root,
        config(),
        request("ask-tool", json!({ "isReadOnly": false })),
    )
    .await;
    assert_eq!(
        denial_code(&decision).as_deref(),
        Some("auto_classifier_denied")
    );
    plugin.dispose().await.unwrap();
}

/// auto 模式分类器不可用时，交互场景的写操作交给用户确认，不产生拒绝。
#[tokio::test]
async fn missing_auto_classifier_asks_instead_of_denying() {
    let (runtime, plugin) = mounted_with(config(), None).await;
    let root = runtime.context();
    set_mode(&root, "auto").await;
    let decision = evaluate_request(
        &root,
        config(),
        request("ask-tool", json!({ "isReadOnly": false })),
    )
    .await;
    assert!(matches!(decision, Ok(PermissionDecision::Ask(_))));
    plugin.dispose().await.unwrap();
}

/// auto 模式分类器不可用时，非交互场景的写操作按拒绝处理，分类码是 `auto_classifier_no_verdict`。
#[tokio::test]
async fn missing_auto_classifier_is_classified_as_no_verdict_when_not_interactive() {
    let runtime = runtime();
    let root = runtime.context();
    mount_launch_mode(&root, core_runtime_services::LaunchMode::NonInteractiveCli).await;
    let plugin = mount_permission_with(&root, config()).await;
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule("deny", "deny-tool", DecisionVote::Deny)],
    )
    .await;
    set_mode(&root, "auto").await;
    let decision = evaluate_request(
        &root,
        config(),
        request("ask-tool", json!({ "isReadOnly": false })),
    )
    .await;
    assert_eq!(
        denial_code(&decision).as_deref(),
        Some("auto_classifier_no_verdict")
    );
    plugin.dispose().await.unwrap();
}

/// 非交互式启动把询问改为拒绝，分类码是 `non_interactive_denied`。
#[tokio::test]
async fn non_interactive_denial_is_classified() {
    let non_interactive = PermissionConfig {
        interactive: false,
        ..config()
    };
    let (runtime, plugin) = mounted_with(non_interactive.clone(), None).await;
    let root = runtime.context();
    set_mode(&root, "default").await;
    let decision = evaluate_request(
        &root,
        non_interactive,
        // 目录外的读取在 default 模式下询问；没有路径的只读调用不是文件操作，不会询问。
        request(
            "ask-tool",
            json!({ "isReadOnly": true, "resolvedFilePath": "/outside/a.txt" }),
        ),
    )
    .await;
    assert_eq!(
        denial_code(&decision).as_deref(),
        Some("non_interactive_denied")
    );
    plugin.dispose().await.unwrap();
}
