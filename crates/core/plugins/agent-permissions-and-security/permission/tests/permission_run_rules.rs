//! 运行级规则：只保存在内存里，按会话和运行隔离，运行结束后删除。
//! 技能或命令声明的 `allowed-tools`、`disallowed-tools` 经运行级规则登记入口进入权限判断。

use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::permission_rules::{
    PermissionRuleSource, RuleManagement,
};
use codeagent_plugin_permission::contracts::services::permission::CordisGetPermissionRuleMatcher;
use codeagent_plugin_permission::permission_rules::{
    ApplyRunRules, EvaluatePermissionRules, GetPermissionRuleMatcherWithDefaults,
    ManagePermissionRules, MemoryRuleStore, run_rule_scope,
};
use cordis_plugin_sdk::Runtime;
use permission_contracts::{ApplyRunPermissionRules, RunPermissionRules};
use serde_json::json;
use std::sync::Arc;

/// 带运行级规则登记入口和规则检查项的测试装置。
struct Harness {
    applier: ApplyRunRules,
    policy: EvaluatePermissionRules,
    rules: Arc<ManagePermissionRules>,
}

fn harness() -> Harness {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let matchers = Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
        CordisGetPermissionRuleMatcher(runtime.context()),
    )));
    let rules = Arc::new(ManagePermissionRules::new(
        Arc::new(MemoryRuleStore::default()),
        matchers,
    ));
    Harness {
        applier: ApplyRunRules::new(rules.clone()),
        policy: EvaluatePermissionRules::new(rules.clone()),
        rules,
    }
}

/// 某次工具调用的判断资料；运行由调用方指定。
fn evaluation(session: &str, run: Option<&str>, tool: &str) -> Evaluation {
    Evaluation {
        request: FrozenToolCall {
            scope: EvaluationScope {
                subject: "subject".into(),
                workspace: None,
                session: session.into(),
                run: run.map(str::to_owned),
            },
            turn_id: "t".into(),
            tool_use_id: "u".into(),
            tool_name: tool.into(),
            tool_version: "1".into(),
            input: json!({}),
        },
        session: SessionSnapshot {
            session_id: session.into(),
            revision: 0,
            binding: ModeBinding {
                mode_id: "default".into(),
                state_schema: "v1".into(),
            },
            state: json!(null),
            pre_plan_mode: None,
            session_paths: SessionPaths::default(),
        },
        rule_outcome: DecisionVote::Abstain,
        paths: Arc::new(
            codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::WorkingDirectories::default(),
        ),
    }
}

/// 登记一批规则并返回回执。
async fn apply(
    applier: &ApplyRunRules,
    session: &str,
    run: &str,
    allow: &[&str],
    deny: &[&str],
) -> permission_contracts::RunRulesReceipt {
    applier
        .apply_run_permission_rules(RunPermissionRules {
            session: session.into(),
            run: run.into(),
            allow: allow.iter().map(|rule| (*rule).to_owned()).collect(),
            deny: deny.iter().map(|rule| (*rule).to_owned()).collect(),
        })
        .await
        .unwrap()
}

/// 规则判断得到的意见。
async fn vote(
    policy: &EvaluatePermissionRules,
    session: &str,
    run: Option<&str>,
    tool: &str,
) -> DecisionVote {
    policy
        .evaluate(&evaluation(session, run, tool))
        .await
        .unwrap()
        .vote
}

/// SDV for run rules allowed tools.
/// # Brief
/// A run-level allow rule lets the named tool run without asking, but only inside the run it
/// was registered for.
#[tokio::test]
async fn sdv_run_allow_rule_applies_only_inside_its_run() {
    let h = harness();
    let receipt = apply(&h.applier, "s", "run-1", &["Read"], &[]).await;
    assert_eq!(receipt.applied, 1);
    assert_eq!(receipt.skipped, 0);
    assert_eq!(
        vote(&h.policy, "s", Some("run-1"), "Read").await,
        DecisionVote::Allow
    );
    assert_eq!(
        vote(&h.policy, "s", Some("run-2"), "Read").await,
        DecisionVote::Ask
    );
    assert_eq!(vote(&h.policy, "s", None, "Read").await, DecisionVote::Ask);
    assert_eq!(
        vote(&h.policy, "other", Some("run-1"), "Read").await,
        DecisionVote::Ask
    );
}

/// SDV for run rules deny precedence.
/// # Brief
/// A run-level deny rule wins over a run-level allow rule for the same tool.
#[tokio::test]
async fn sdv_run_deny_rule_wins_over_allow() {
    let h = harness();
    apply(&h.applier, "s", "run-1", &["Bash"], &["Bash"]).await;
    assert_eq!(
        vote(&h.policy, "s", Some("run-1"), "Bash").await,
        DecisionVote::Deny
    );
}

/// SDV for run rules content-level allow.
/// # Brief
/// A content-level run allow rule covers the builtin ask rule for the same command.
#[tokio::test]
async fn sdv_run_content_allow_rule_covers_a_builtin_ask() {
    let h = harness();
    apply(&h.applier, "s", "run-1", &["Bash(kubectl get pods:*)"], &[]).await;
    let vote = h
        .policy
        .evaluate(&Evaluation {
            request: FrozenToolCall {
                scope: EvaluationScope {
                    subject: "subject".into(),
                    workspace: None,
                    session: "s".into(),
                    run: Some("run-1".into()),
                },
                turn_id: "t".into(),
                tool_use_id: "u".into(),
                tool_name: "Bash".into(),
                tool_version: "1".into(),
                input: json!({ "command": "kubectl get pods -A" }),
            },
            ..evaluation("s", Some("run-1"), "Bash")
        })
        .await
        .unwrap()
        .vote;
    assert_eq!(vote, DecisionVote::Allow);
}

/// SDV for run rules cleanup.
/// # Brief
/// Removing the rules of a finished run makes them stop applying at once; the same session's
/// other runs keep theirs.
#[tokio::test]
async fn sdv_run_rules_removed_with_their_run() {
    let h = harness();
    apply(&h.applier, "s", "run-1", &["Read"], &[]).await;
    apply(&h.applier, "s", "run-2", &["Write"], &[]).await;
    h.rules.remove_run_rules("s", "run-1").await.unwrap();
    assert_eq!(
        vote(&h.policy, "s", Some("run-1"), "Read").await,
        DecisionVote::Ask
    );
    assert_eq!(
        vote(&h.policy, "s", Some("run-2"), "Write").await,
        DecisionVote::Allow
    );
}

/// SDV for run rules invalid entries.
/// # Brief
/// Entries that cannot be parsed are skipped and counted; the valid ones are still registered.
#[tokio::test]
async fn sdv_run_rules_skip_invalid_entries() {
    let h = harness();
    let receipt = apply(&h.applier, "s", "run-1", &["Read", "NotATool("], &[]).await;
    assert_eq!(receipt.applied, 1);
    assert_eq!(receipt.skipped, 1);
    assert_eq!(
        vote(&h.policy, "s", Some("run-1"), "Read").await,
        DecisionVote::Allow
    );
}

/// SDV for run rules source.
/// # Brief
/// Rules registered for a run carry the `Command` source and live under the run scope.
#[tokio::test]
async fn sdv_run_rules_carry_the_command_source() {
    let h = harness();
    apply(&h.applier, "s", "run-1", &["Read"], &[]).await;
    let view = h
        .rules
        .get_permission_rules(run_rule_scope("s", "run-1"))
        .await
        .unwrap();
    assert_eq!(view.rules.len(), 1);
    assert_eq!(view.rules[0].source, PermissionRuleSource::Command);
}
