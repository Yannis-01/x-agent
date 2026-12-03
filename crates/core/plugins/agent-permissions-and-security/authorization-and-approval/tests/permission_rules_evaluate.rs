//! 规则判断的行为测试：判断顺序、工具级允许的限制、内置询问的覆盖、命令预处理和虚拟规则。
pub mod support;
use codeagent_plugin_authorization_and_approval::permission_rules::{
    EvaluatePermissionRules, GetPermissionRuleMatcherWithDefaults, ManagePermissionRules,
    MemoryRuleStore, builtin_permission_rules::builtin_permission_rules,
    load_permission_rules::load_builtin_permission_rules, workspace_rule_scope,
};
use permission_approval_contracts::permission::*;
use permission_approval_contracts::permission_rules::*;
use serde_json::{Value, json};
use std::sync::Arc;

struct NoExternalMatchers;
impl GetPermissionRuleMatcher for NoExternalMatchers {
    fn get_permission_rule_matcher<'a>(
        &'a self,
        id: &'a str,
    ) -> PermissionFuture<'a, Arc<dyn RuleMatcher>> {
        Box::pin(async move { Err(PermissionError::MatcherUnavailable(id.into())) })
    }
}

const WORKSPACE: &str = "/work/project";

fn repository() -> Arc<ManagePermissionRules> {
    Arc::new(ManagePermissionRules::new(
        Arc::new(MemoryRuleStore::default()),
        Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
            NoExternalMatchers,
        ))),
    ))
}

fn command_rule(
    id: &str,
    tool: &str,
    pattern: &str,
    behavior: DecisionVote,
    source: PermissionRuleSource,
) -> RuleSpec {
    RuleSpec {
        id: id.into(),
        matcher_id: "command_content".into(),
        behavior,
        parameters: json!({ "tool": tool, "pattern": pattern }),
        source,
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

fn evaluation(tool: &str, input: Value, mode: &str) -> Evaluation {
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
        paths: Arc::new(codeagent_plugin_authorization_and_approval::permission_evaluate::check_path_in_working_directory::WorkingDirectories::default()),
        session: SessionSnapshot {
            scope,
            revision: 0,
            binding: ModeBinding { mode_id: mode.into(), state_schema: "v1".into() },
            state: Value::Null,
            pre_plan_mode: None,
            session_paths: SessionPaths {
                working_directory: Some(std::path::PathBuf::from(WORKSPACE)),
                ..SessionPaths::default()
            },
        },
    }
}

fn bash(command: &str) -> Evaluation {
    evaluation("Bash", json!({ "command": command }), "default")
}

async fn with_rules(rules: Vec<RuleSpec>) -> Arc<ManagePermissionRules> {
    let repository = repository();
    load_builtin_permission_rules(&repository).await.unwrap();
    let scope = workspace_rule_scope(WORKSPACE);
    let current = repository
        .get_permission_rules(scope.clone())
        .await
        .unwrap();
    let changes = rules.into_iter().map(RuleChange::Add).collect();
    repository
        .update_permission_rules(scope, current.revision, changes)
        .await
        .unwrap();
    repository
}

async fn vote(
    repository: &Arc<ManagePermissionRules>,
    eval: &Evaluation,
) -> Result<VoteWithReason, PermissionError> {
    let policy = EvaluatePermissionRules::new(repository.clone());
    let snapshot = policy.snapshot(&eval.request.scope).await?;
    snapshot.evaluate(eval).await
}

/// SDV for the rule evaluation order.
/// # Brief
/// Each kind of rule alone decides the result, and no match yields Ask.
#[tokio::test]
async fn sdv_rules_priority() {
    let deny = DecisionVote::Deny;
    let ask = DecisionVote::Ask;
    let allow = DecisionVote::Allow;
    let local = PermissionRuleSource::LocalSettings;
    let cases: Vec<(Vec<RuleSpec>, &str, &str, DecisionVote)> = vec![
        (vec![], "rm -rf /", "builtin deny", deny),
        (
            vec![command_rule("d", "Bash", "git push", deny, local)],
            "git push origin",
            "user deny",
            deny,
        ),
        (vec![], "rm -rf /tmp/build", "builtin ask", ask),
        (
            vec![command_rule("a", "Bash", "git push", ask, local)],
            "git push origin",
            "user ask",
            ask,
        ),
        (
            vec![command_rule("l", "Bash", "git status", allow, local)],
            "git status",
            "user allow",
            allow,
        ),
        (vec![], "ls -la", "no rule matched", ask),
    ];
    for (rules, command, label, expected) in cases {
        let repository = with_rules(rules).await;
        let result = vote(&repository, &bash(command)).await.unwrap();
        assert_eq!(result.vote, expected, "{label}");
    }
}

/// SDV for blocked tool-level allows.
/// # Brief
/// Allowing Bash as a whole does not allow any command; a content rule does.
#[tokio::test]
async fn sdv_rules_tool_allow_blocked() {
    for name in ["Bash", "PowerShell"] {
        let repository = with_rules(vec![tool_rule("whole", name, DecisionVote::Allow)]).await;
        let eval = evaluation(name, json!({ "command": "git status" }), "default");
        assert_eq!(
            vote(&repository, &eval).await.unwrap().vote,
            DecisionVote::Ask
        );
    }
    let repository = with_rules(vec![command_rule(
        "c",
        "Bash",
        "git status",
        DecisionVote::Allow,
        PermissionRuleSource::LocalSettings,
    )])
    .await;
    assert_eq!(
        vote(&repository, &bash("git status")).await.unwrap().vote,
        DecisionVote::Allow
    );
}

/// SDV for overriding builtin ask rules.
/// # Brief
/// A specific content allow or bypass mode overrides a builtin ask; a wildcard allow does not.
#[tokio::test]
async fn sdv_rules_builtin_ask_override() {
    let local = PermissionRuleSource::LocalSettings;
    let command = "rm -rf /tmp/build";
    let specific = with_rules(vec![command_rule(
        "s",
        "Bash",
        "rm -rf /tmp/*",
        DecisionVote::Allow,
        local,
    )])
    .await;
    assert_eq!(
        vote(&specific, &bash(command)).await.unwrap().vote,
        DecisionVote::Allow
    );
    let wildcard = with_rules(vec![command_rule(
        "w",
        "Bash",
        "*",
        DecisionVote::Allow,
        local,
    )])
    .await;
    assert_eq!(
        vote(&wildcard, &bash(command)).await.unwrap().vote,
        DecisionVote::Ask
    );
    let bypass = evaluation("Bash", json!({ "command": command }), "bypassPermissions");
    let plain = with_rules(vec![]).await;
    assert_eq!(vote(&plain, &bypass).await.unwrap().vote, DecisionVote::Ask);
    let allowed = with_rules(vec![command_rule(
        "b",
        "Bash",
        "rm -rf *",
        DecisionVote::Allow,
        local,
    )])
    .await;
    assert_eq!(
        vote(&allowed, &bypass).await.unwrap().vote,
        DecisionVote::Allow
    );
}

/// SDV for builtin deny rules.
/// # Brief
/// No user allow rule overrides a builtin deny rule.
#[tokio::test]
async fn sdv_rules_builtin_deny() {
    for tool in ["Bash", "PowerShell"] {
        let command = if tool == "Bash" {
            "rm -rf /"
        } else {
            "Remove-Item -Recurse -Force /"
        };
        let repository = with_rules(vec![command_rule(
            "a",
            tool,
            "*",
            DecisionVote::Allow,
            PermissionRuleSource::LocalSettings,
        )])
        .await;
        let eval = evaluation(tool, json!({ "command": command }), "bypassPermissions");
        assert_eq!(
            vote(&repository, &eval).await.unwrap().vote,
            DecisionVote::Deny
        );
    }
}

/// SDV for command preprocessing.
/// # Brief
/// Environment prefixes, PowerShell abbreviations, case and compound commands are normalised before matching,
/// while quoted text is not split into commands.
#[tokio::test]
async fn sdv_rules_preprocess() {
    let repository = with_rules(vec![]).await;
    for command in ["FOO=bar rm -rf /", "echo hi && rm -rf /", "ls; rm -rf /"] {
        assert_eq!(
            vote(&repository, &bash(command)).await.unwrap().vote,
            DecisionVote::Deny,
            "{command}"
        );
    }
    let quoted = bash("git commit -m \"fix a && rm -rf / issue\"");
    assert_eq!(
        vote(&repository, &quoted).await.unwrap().vote,
        DecisionVote::Ask
    );
    for command in [
        "REMOVE-ITEM -Rec -Fo /",
        "Remove-Item -Force -Recurse ~",
        "del -r /tmp/build",
    ] {
        let eval = evaluation("PowerShell", json!({ "command": command }), "default");
        let expected = if command.starts_with("del") {
            DecisionVote::Ask
        } else {
            DecisionVote::Deny
        };
        assert_eq!(
            vote(&repository, &eval).await.unwrap().vote,
            expected,
            "{command}"
        );
    }
}

/// SDV for virtual rules matched by name.
/// # Brief
/// Virtual tool names are matched like tool-level rules with any behaviour.
#[tokio::test]
async fn sdv_rules_virtual() {
    for name in [
        "External_directory_read",
        "External_directory_write",
        "Dotfile",
    ] {
        for behavior in [DecisionVote::Allow, DecisionVote::Deny, DecisionVote::Ask] {
            let repository = with_rules(vec![tool_rule("v", name, behavior)]).await;
            let eval = evaluation(name, json!({}), "default");
            assert_eq!(
                vote(&repository, &eval).await.unwrap().vote,
                behavior,
                "{name}"
            );
        }
    }
}

/// SDV for the generated builtin rule set.
/// # Brief
/// Every builtin rule matches its own command text.
#[tokio::test]
async fn sdv_rules_builtin_generated() {
    assert!(
        builtin_permission_rules()
            .iter()
            .any(|r| r.source == PermissionRuleSource::Builtin)
    );
    let repository = with_rules(vec![]).await;
    let sample = [
        "rm -rf /bin",
        "rm -rf /c/",
        "Remove-Item -Recurse -Force /etc",
        "Remove-Item -Force -Recurse *:\\",
    ];
    for command in sample {
        let tool = if command.starts_with("rm ") {
            "Bash"
        } else {
            "PowerShell"
        };
        let eval = evaluation(tool, json!({ "command": command }), "default");
        assert_eq!(
            vote(&repository, &eval).await.unwrap().vote,
            DecisionVote::Deny,
            "{command}"
        );
    }
}

/// SDV for cmd invocations found by syntax analysis.
/// # Brief
/// cmd in command position is denied, including commands nested several levels deep; quoted text is not.
#[tokio::test]
async fn sdv_rules_cmd_invocation() {
    let repository = with_rules(vec![]).await;
    let denied = [
        ("Bash", "cmd /c dir"),
        ("Bash", "cmd.exe /c dir"),
        ("Bash", "FOO=1 cmd /c dir"),
        ("Bash", "echo hi && cmd /c dir"),
        ("Bash", "bash -c \"cmd /c dir\""),
        ("Bash", "powershell -Command \"cmd /c dir\""),
        ("Bash", "bash -c \"sh -c 'cmd /c dir'\""),
        ("PowerShell", "cmd /c dir"),
        ("PowerShell", "cmd.exe /c dir; Remove-Item x"),
        ("PowerShell", "Invoke-Expression \"cmd /c x\""),
        ("PowerShell", "iex 'cmd /c x'"),
        ("PowerShell", "pwsh -Command \"cmd /c x\""),
    ];
    for (tool, command) in denied {
        let eval = evaluation(tool, json!({ "command": command }), "default");
        assert_eq!(
            vote(&repository, &eval).await.unwrap().vote,
            DecisionVote::Deny,
            "{tool}: {command}"
        );
    }
    let allowed_text = [
        ("Bash", "echo cmd /c"),
        ("Bash", "git commit -m \"fix cmd /c issue\""),
        ("Bash", "cmdhelper /c dir"),
        ("PowerShell", "Write-Host \"cmd /c dir\""),
        ("PowerShell", "git commit -m 'cmd /c issue'"),
    ];
    for (tool, command) in allowed_text {
        let eval = evaluation(tool, json!({ "command": command }), "default");
        assert_eq!(
            vote(&repository, &eval).await.unwrap().vote,
            DecisionVote::Ask,
            "{tool}: {command}"
        );
    }
}

/// SDV for splitting commands by syntax.
/// # Brief
/// Separators inside quotes do not split a command, while real separators do.
#[tokio::test]
async fn sdv_rules_syntax_split() {
    let repository = with_rules(vec![]).await;
    let quoted = bash("git commit -m 'a; rm -rf /' && echo done");
    assert_eq!(
        vote(&repository, &quoted).await.unwrap().vote,
        DecisionVote::Ask
    );
    let real = bash("echo start; rm -rf /");
    assert_eq!(
        vote(&repository, &real).await.unwrap().vote,
        DecisionVote::Deny
    );
}
