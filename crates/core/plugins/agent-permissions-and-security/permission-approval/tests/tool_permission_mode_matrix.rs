//! 权限模式对照表，以及 Bash 和 PowerShell 的规则行为。每条链路挂载一个真实工具、工具运行时、配置、
//! 权限和审批插件；多个带入参改写的工具目前不能共用一个运行时，见
//! `tool_permission_approval_chain.rs` 开头的说明。
pub mod support;
use codeagent_plugin_permission::PermissionConfig;
use codeagent_plugin_permission::contracts::permission::DecisionVote;
use codeagent_plugin_permission::contracts::permission_rules::{PermissionRuleSource, RuleSpec};
use codeagent_plugin_permission_approval::contracts::permission_approval::ReplyChoice;
use serde_json::json;
use support::tool_chain::{Chain, Verdict};
use tool_execution_contracts::{ToolCall, ToolResult};

/// 一次调用在权限判断处的去向：直接执行、被拒绝，或者交给用户审批。
#[derive(Debug)]
enum Decision {
    Allowed,
    Denied(String),
    Asked,
}

fn completed(outcome: Verdict, what: &str) -> ToolResult {
    match outcome {
        Verdict::Completed(result) => result,
        Verdict::Denied { reason } => panic!("{what} was denied: {reason}"),
    }
}

/// 发起一次调用，观察它停在审批里还是直接结束；停在审批里时回复“允许一次”并确认它随后执行完成。
async fn probe(chain: &Chain, call: ToolCall) -> Decision {
    let mut invoking = Some(chain.start(call));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let decision = loop {
        if invoking.as_ref().unwrap().is_finished() {
            break match support::tool_chain::verdict(&invoking.take().unwrap().await.unwrap()) {
                Verdict::Completed(_) => Decision::Allowed,
                Verdict::Denied { reason } => Decision::Denied(reason),
            };
        }
        if !chain.list_pending().await.permissions.is_empty() {
            break Decision::Asked;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the call neither finished nor created an approval request"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    if matches!(decision, Decision::Asked) {
        let pending = chain.wait_pending().await;
        chain.reply(&pending.id, ReplyChoice::Once).await;
        let result = invoking.take().unwrap().await.unwrap();
        assert!(
            matches!(
                result.outcome(),
                Ok(tool_execution_contracts::ToolOutcome::Completed(_))
            ),
            "the call did not run after a Once reply: {:?}",
            result.outcome()
        );
    }
    decision
}

fn sample_call(chain: &Chain, tool: &str) -> ToolCall {
    match tool {
        "read" => chain.call("Read", "call", json!({"file_path": "notes.txt"})),
        "write" => chain.call(
            "Write",
            "call",
            json!({"file_path": "new.txt", "content": "x"}),
        ),
        "edit" => chain.call(
            "Edit",
            "call",
            json!({"file_path": "notes.txt", "old_string": "a", "new_string": "b"}),
        ),
        "bash" => chain.call("Bash", "call", json!({"command": "echo sample"})),
        "powershell" => chain.call(
            "PowerShell",
            "call",
            json!({"command": "Write-Output 'sample'"}),
        ),
        other => panic!("unknown tool {other}"),
    }
}

/// SDV for the six permission modes against every real tool.
/// # Brief
/// Each cell mounts one real tool in one permission mode and sends one call without any user rule.
/// default mode runs Read because it is a read-only call on a path inside the working directory;
/// Write, Edit and the shells still ask. Read is read-only, so plan mode runs it; the other tools
/// write or run commands, so plan mode and dontAsk mode deny them. acceptEdits mode allows Write and
/// Edit because both tools declare their target path inside the working directory; shell commands
/// have no file path and still ask.
#[tokio::test]
async fn every_permission_mode_routes_every_tool_as_designed() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Expect {
        Allowed,
        Denied,
        Asked,
    }
    let asked = Expect::Asked;
    let cells: [(&str, &str, Expect); 25] = [
        ("read", "default", Expect::Allowed),
        ("read", "plan", Expect::Allowed),
        ("read", "acceptEdits", asked),
        ("read", "dontAsk", Expect::Denied),
        ("read", "bypassPermissions", Expect::Allowed),
        ("write", "default", asked),
        ("write", "plan", Expect::Denied),
        ("write", "acceptEdits", Expect::Allowed),
        ("write", "dontAsk", Expect::Denied),
        ("write", "bypassPermissions", Expect::Allowed),
        ("edit", "default", asked),
        ("edit", "plan", Expect::Denied),
        ("edit", "acceptEdits", Expect::Allowed),
        ("edit", "dontAsk", Expect::Denied),
        ("edit", "bypassPermissions", Expect::Allowed),
        ("bash", "default", asked),
        ("bash", "plan", Expect::Denied),
        ("bash", "acceptEdits", asked),
        ("bash", "dontAsk", Expect::Denied),
        ("bash", "bypassPermissions", Expect::Allowed),
        ("powershell", "default", asked),
        ("powershell", "plan", Expect::Denied),
        ("powershell", "acceptEdits", asked),
        ("powershell", "dontAsk", Expect::Denied),
        ("powershell", "bypassPermissions", Expect::Allowed),
    ];
    let mut checked = 0;
    for (tool, mode, expected) in cells {
        if tool == "powershell" && !cfg!(windows) {
            continue;
        }
        let chain = Chain::mount_tool(tool).await;
        std::fs::write(chain.workspace.join("notes.txt"), "notes\n").unwrap();
        chain.set_mode(mode).await;
        let cell = format!("{tool} in {mode} mode");
        match (probe(&chain, sample_call(&chain, tool)).await, expected) {
            (Decision::Allowed, Expect::Allowed) => {}
            (Decision::Denied(_), Expect::Denied) => {}
            (Decision::Asked, Expect::Asked) => {}
            (actual, _) => panic!("{cell}: expected {expected:?}, got {actual:?}"),
        }
        support::tool_chain::assert_no_pending(&chain).await;
        checked += 1;
    }
    assert_eq!(checked, if cfg!(windows) { 25 } else { 20 });
}

/// SDV for auto mode without a classifier.
/// # Brief
/// With no model classifier auto mode runs read-only calls and hands every write to the user.
#[tokio::test]
async fn auto_mode_without_a_classifier_allows_read_only_and_asks_for_the_rest() {
    for (tool, read_only) in [("read", true), ("write", false), ("bash", false)] {
        let chain = Chain::mount_tool(tool).await;
        std::fs::write(chain.workspace.join("notes.txt"), "notes\n").unwrap();
        chain.set_mode("auto").await;
        let cell = format!("{tool} in auto mode without a classifier");
        match probe(&chain, sample_call(&chain, tool)).await {
            Decision::Allowed if read_only => {}
            Decision::Asked if !read_only => {}
            actual => panic!("{cell}: unexpected {actual:?}"),
        }
        support::tool_chain::assert_no_pending(&chain).await;
    }
}

/// SDV for auto mode without a classifier in a non-interactive launch.
/// # Brief
/// With no model classifier and no interactive caller, auto mode runs read-only calls and denies
/// everything else without asking.
#[tokio::test]
async fn auto_mode_without_a_classifier_denies_writes_when_not_interactive() {
    for (tool, read_only) in [("read", true), ("write", false), ("bash", false)] {
        let chain = Chain::mount_tools_with_launch(
            PermissionConfig::default(),
            &[tool],
            core_runtime_services::LaunchMode::NonInteractiveCli,
        )
        .await;
        std::fs::write(chain.workspace.join("notes.txt"), "notes\n").unwrap();
        chain.set_mode("auto").await;
        let cell = format!("{tool} in non-interactive auto mode without a classifier");
        match probe(&chain, sample_call(&chain, tool)).await {
            Decision::Allowed if read_only => {}
            Decision::Denied(reason) if !read_only => assert!(!reason.is_empty()),
            actual => panic!("{cell}: unexpected {actual:?}"),
        }
        support::tool_chain::assert_no_pending(&chain).await;
    }
}

/// 两个 Shell 工具：链路里挂载用的名字、工具名和一条无害命令。
fn shells() -> Vec<(&'static str, &'static str, &'static str)> {
    let mut shells = vec![("bash", "Bash", "echo shell-ok")];
    if cfg!(windows) {
        shells.push(("powershell", "PowerShell", "Write-Output 'shell-ok'"));
    }
    shells
}

/// SDV for shell tools and the built-in ask and deny rules.
/// # Brief
/// A command covered by a built-in deny rule is denied even in bypassPermissions mode. A command that
/// the built-in rules only ask about runs in bypassPermissions mode. A tool-level allow rule never
/// lifts the question for Bash or PowerShell.
#[tokio::test]
async fn shell_builtin_rules_hold_and_tool_level_allow_rules_do_not_lift_them() {
    for (tool, name, _) in shells() {
        let denied_command = match name {
            "Bash" => "rm -rf /",
            _ => "Remove-Item -Recurse -Force C:\\",
        };
        let asked_command = match name {
            "Bash" => "rm -rf build",
            _ => "Remove-Item -Recurse build",
        };
        for mode in ["default", "bypassPermissions"] {
            let chain = Chain::mount_tool(tool).await;
            chain.set_mode(mode).await;
            let cell = format!("{name} built-in denied command in {mode} mode");
            match probe(
                &chain,
                chain.call(name, "call", json!({"command": denied_command})),
            )
            .await
            {
                Decision::Denied(_) => {}
                actual => panic!("{cell}: unexpected {actual:?}"),
            }
            support::tool_chain::assert_no_pending(&chain).await;
        }

        let chain = Chain::mount_tool(tool).await;
        chain.set_mode("bypassPermissions").await;
        let cell = format!("{name} built-in ask command in bypassPermissions mode");
        // 两条命令都只针对工作目录里不存在的目录，不会真的删除任何东西。
        match probe(
            &chain,
            chain.call(name, "call", json!({"command": asked_command})),
        )
        .await
        {
            Decision::Allowed => {}
            actual => panic!("{cell}: unexpected {actual:?}"),
        }

        let chain = Chain::mount_tool(tool).await;
        chain
            .add_rule(Chain::tool_rule(name, DecisionVote::Allow))
            .await;
        let cell = format!("{name} with a tool-level allow rule");
        match probe(&chain, sample_call(&chain, tool)).await {
            Decision::Asked => {}
            actual => panic!("{cell}: unexpected {actual:?}"),
        }
    }
}

/// SDV for shell commands without any matching rule.
/// # Brief
/// An ordinary command asks the user and runs after a Once reply, returning the real interpreter output.
#[tokio::test]
async fn shell_commands_run_after_a_once_reply() {
    for (tool, name, command) in shells() {
        let chain = Chain::mount_tool(tool).await;
        let invoking = chain.start(chain.call(name, "call-shell", json!({"command": command})));
        let pending = chain.wait_pending().await;
        assert!(!invoking.is_finished(), "{name} ran before the reply");
        chain.reply(&pending.id, ReplyChoice::Once).await;
        let result = completed(support::tool_chain::verdict(&invoking.await.unwrap()), name);
        assert!(
            result.content.contains("shell-ok"),
            "{name}: {}",
            result.content
        );
    }
}

/// SDV for the Always reply and command rules on shell tools.
/// # Brief
/// An Always reply adds an allow rule for that exact command: the same command runs again without a
/// request, another command still asks. A content allow rule covering several commands lets all of
/// them run without requests.
#[tokio::test]
async fn shell_always_allow_covers_the_exact_command_and_command_rules_cover_a_pattern() {
    for (tool, name, command) in shells() {
        let other = match name {
            "Bash" => "echo shell-other",
            _ => "Write-Output 'shell-other'",
        };
        let chain = Chain::mount_tool(tool).await;
        let invoking = chain.start(chain.call(name, "call-first", json!({"command": command})));
        let pending = chain.wait_pending().await;
        chain.reply(&pending.id, ReplyChoice::Always).await;
        completed(support::tool_chain::verdict(&invoking.await.unwrap()), name);

        let cell = format!("{name} same command after Always");
        match probe(
            &chain,
            chain.call(name, "call-same", json!({"command": command})),
        )
        .await
        {
            Decision::Allowed => {}
            actual => panic!("{cell}: unexpected {actual:?}"),
        }
        let cell = format!("{name} another command after Always");
        match probe(
            &chain,
            chain.call(name, "call-other", json!({"command": other})),
        )
        .await
        {
            Decision::Asked => {}
            actual => panic!("{cell}: unexpected {actual:?}"),
        }

        let chain = Chain::mount_tool(tool).await;
        chain
            .add_rule(RuleSpec {
                id: "Session/shell-content".into(),
                matcher_id: "command_content".into(),
                behavior: DecisionVote::Allow,
                parameters: json!({"tool": name, "pattern": "echo *"}),
                source: PermissionRuleSource::Session,
            })
            .await;
        let covered = match name {
            "Bash" => "echo covered",
            _ => "echo covered",
        };
        let cell = format!("{name} command covered by a content allow rule");
        match probe(
            &chain,
            chain.call(name, "call-covered", json!({"command": covered})),
        )
        .await
        {
            Decision::Allowed => {}
            actual => panic!("{cell}: unexpected {actual:?}"),
        }
        let cell = format!("{name} command not covered by a content allow rule");
        let uncovered = match name {
            "Bash" => "printf uncovered",
            _ => "Write-Output 'uncovered'",
        };
        match probe(
            &chain,
            chain.call(name, "call-uncovered", json!({"command": uncovered})),
        )
        .await
        {
            Decision::Asked => {}
            actual => panic!("{cell}: unexpected {actual:?}"),
        }
    }
}

/// SDV for a rejected shell command.
/// # Brief
/// A Reject reply denies the command and nothing is written to the working directory.
#[tokio::test]
async fn rejected_shell_command_does_not_run() {
    for (tool, name, _) in shells() {
        let chain = Chain::mount_tool(tool).await;
        let create = match name {
            "Bash" => "echo rejected > rejected.txt",
            _ => "Set-Content -Path rejected.txt -Value rejected",
        };
        let invoking = chain.start(chain.call(name, "call-reject", json!({"command": create})));
        let pending = chain.wait_pending().await;
        chain.reply(&pending.id, ReplyChoice::Reject).await;
        match support::tool_chain::verdict(&invoking.await.unwrap()) {
            Verdict::Denied { .. } => {}
            Verdict::Completed(_) => panic!("{name} ran after a Reject reply"),
        }
        assert!(!chain.workspace.join("rejected.txt").exists(), "{name}");
    }
}
