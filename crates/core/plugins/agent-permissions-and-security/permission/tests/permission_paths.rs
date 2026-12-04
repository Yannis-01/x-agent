//! 路径相关的两处行为：路径规范化会去掉 ".."；文件路径规则同时识别 "file_path" 和 "path" 两种参数名。
pub mod support;
use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::permission_rules::*;
use codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::{
    WorkingDirectories, normalize_path,
};
use codeagent_plugin_permission::permission_rules::{
    EvaluatePermissionRules, GetPermissionRuleMatcherWithDefaults, ManagePermissionRules,
    MemoryRuleStore, load_permission_rules::load_builtin_permission_rules, workspace_rule_scope,
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

/// 不接入外部匹配器；内置的五种匹配器已经够用。
struct NoExternalMatchers;
impl GetPermissionRuleMatcher for NoExternalMatchers {
    fn get_permission_rule_matcher<'a>(
        &'a self,
        id: &'a str,
    ) -> PermissionFuture<'a, Arc<dyn RuleMatcher>> {
        Box::pin(async move { Err(PermissionError::MatcherUnavailable(id.into())) })
    }
}

/// SDV for lexical parent-segment removal in path normalization.
/// # Brief
/// A path that does not exist keeps its meaning after normalization: "a/../b" becomes "b"; a leading
/// ".." pops the segment before it.
#[test]
fn sdv_normalize_path_removes_parent_segments() {
    let base = std::env::temp_dir().join("codex-normalize-missing");
    let inside = base.join("a").join("..").join("b");
    assert!(
        !inside.exists(),
        "the test needs a path that does not exist"
    );
    assert_eq!(normalize_path(&inside), normalize_path(&base.join("b")));
    assert_eq!(
        normalize_path(&base.join("missing").join("..")),
        normalize_path(&base)
    );
}

fn evaluation(tool: &str, input: Value) -> Evaluation {
    let scope = EvaluationScope {
        subject: "alice".into(),
        workspace: Some("w".into()),
        session: "s".into(),
    };
    Evaluation {
        request: FrozenToolCall {
            scope: scope.clone(),
            turn_id: "t".into(),
            tool_use_id: "u".into(),
            tool_name: tool.into(),
            tool_version: "1".into(),
            input,
        },
        rule_outcome: DecisionVote::Abstain,
        paths: Arc::new(WorkingDirectories::default()),
        session: SessionSnapshot {
            scope,
            revision: 0,
            binding: ModeBinding {
                mode_id: "default".into(),
                state_schema: "builtin-mode/v1".into(),
            },
            state: Value::Null,
            pre_plan_mode: None,
            session_paths: SessionPaths {
                working_directory: Some(PathBuf::from("/work/project")),
                ..SessionPaths::default()
            },
        },
    }
}

fn path_rule(id: &str, tool: &str, pattern: &str) -> RuleSpec {
    RuleSpec {
        id: id.into(),
        matcher_id: "file_path_content".into(),
        behavior: DecisionVote::Allow,
        parameters: json!({ "tool": tool, "pattern": pattern }),
        source: PermissionRuleSource::LocalSettings,
    }
}

/// SDV for file-path rules on tools that name the argument "path".
/// # Brief
/// A Glob(...) rule matches a Glob call whose argument is "path"; a Read(...) rule still matches
/// "file_path"; a rule for another directory does not match.
#[tokio::test]
async fn sdv_file_path_rules_match_both_argument_names() {
    let repository = Arc::new(ManagePermissionRules::new(
        Arc::new(MemoryRuleStore::default()),
        Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
            NoExternalMatchers,
        ))),
    ));
    load_builtin_permission_rules(&repository).await.unwrap();
    let scope = workspace_rule_scope("/work/project");
    let current = repository
        .get_permission_rules(scope.clone())
        .await
        .unwrap();
    repository
        .update_permission_rules(
            scope,
            current.revision,
            vec![
                RuleChange::Add(path_rule("glob-src", "Glob", "src/*")),
                RuleChange::Add(path_rule("read-docs", "Read", "docs/*")),
            ],
        )
        .await
        .unwrap();
    let policy = EvaluatePermissionRules::new(repository);

    let glob = policy
        .evaluate(&evaluation("Glob", json!({ "path": "src/main.rs" })))
        .await
        .unwrap();
    assert_eq!(glob.vote, DecisionVote::Allow, "{}", glob.reason);
    let read = policy
        .evaluate(&evaluation(
            "Read",
            json!({ "file_path": "docs/readme.md" }),
        ))
        .await
        .unwrap();
    assert_eq!(read.vote, DecisionVote::Allow, "{}", read.reason);
    let elsewhere = policy
        .evaluate(&evaluation("Glob", json!({ "path": "other/main.rs" })))
        .await
        .unwrap();
    assert_ne!(elsewhere.vote, DecisionVote::Allow, "{}", elsewhere.reason);
}
