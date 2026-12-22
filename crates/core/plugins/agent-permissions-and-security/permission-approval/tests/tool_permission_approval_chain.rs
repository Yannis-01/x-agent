//! 工具调用到权限审批的整条链路：真实的文件工具或 Bash、工具运行时、配置、权限和审批插件装在同一个
//! 运行时里，工具调用从工具运行时的公开接口进入，验证各种权限模式下权限判断和审批的结果。
//!
//! 每条链路只挂载一个真实工具。工具运行时目前把入参改写事件只送给最先登记的改写器，多个带入参改写器的
//! 工具不能共用一个运行时；见 [`several_tools_with_input_rewriters_share_one_runtime`]。
pub mod support;
use codeagent_plugin_permission::contracts::permission::{
    DecisionVote, Evaluation, PermissionFuture,
};
use codeagent_plugin_permission::contracts::permission_rules::PermissionRuleSource;
use codeagent_plugin_permission::permission_modes::{AutoClassifier, AutoClassify};
use codeagent_plugin_permission::{EXIT_PLAN_MODE, PermissionConfig};
use codeagent_plugin_permission_approval::contracts::ManagePermissionApproval as _;
use codeagent_plugin_permission_approval::contracts::permission_approval::ReplyChoice;
use serde_json::json;
use std::sync::Arc;
use support::tool_chain::{Chain, Verdict, assert_no_pending, verdict};
use tool_execution_contracts::{
    ToolBodyOutput, ToolCall, ToolCatalog, ToolDefinition, ToolEffect, ToolExecutor, ToolRawOutput,
    ToolResult,
};

/// 注册一个只读、没有目标路径的工具，模拟 ToolSearch 这类不访问文件的工具。
async fn register_pathless_read_only_tool(chain: &Chain, name: &str) {
    let executor: ToolExecutor = Arc::new(|_| {
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                "matches": ["Read"],
            }))))
        })
    });
    let definition = ToolDefinition::new(
        tool_execution_contracts::ToolName::new(name).unwrap(),
        "Search the deferred tool index",
        json!({"type": "object", "properties": {}}),
        Vec::new(),
        None,
        executor,
        Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                content: raw.value().to_string(),
                structured: Some(raw.value().clone()),
                truncated: false,
                is_error: false,
            })
        }),
    )
    .unwrap()
    .with_effect(ToolEffect::ReadOnly);
    chain
        .service
        .register(
            &chain.authority.root_scope(),
            definition,
            tool_execution_contracts::ToolRegistrationOptions::new(
                tool_execution_contracts::ToolRegistrationOwner::new(),
                tool_execution_contracts::ToolSourceId::new("test/chain/pathless").unwrap(),
            ),
        )
        .unwrap();
}

/// 固定结论的 auto 模式分类器，代替模型判断。
struct FixedClassifier(AutoClassify);
impl AutoClassifier for FixedClassifier {
    fn classify<'a>(&'a self, _: &'a Evaluation) -> PermissionFuture<'a, AutoClassify> {
        Box::pin(async move { Ok(self.0) })
    }
}

/// 挂载一个工具，并给 auto 模式一个固定结论的分类器。
async fn mount_tool_with_classifier(tool: &str, classify: AutoClassify) -> Chain {
    Chain::mount_tools(
        PermissionConfig {
            auto_classifier: Some(Arc::new(FixedClassifier(classify))),
            ..PermissionConfig::default()
        },
        &[tool],
    )
    .await
}

fn write_call(chain: &Chain, file: &str, content: &str) -> ToolCall {
    chain.call(
        "Write",
        "call-write",
        json!({"file_path": file, "content": content}),
    )
}

fn read_call(chain: &Chain, file: &str) -> ToolCall {
    chain.call("Read", "call-read", json!({"file_path": file}))
}

fn completed(outcome: Verdict, what: &str) -> ToolResult {
    match outcome {
        Verdict::Completed(result) => result,
        Verdict::Denied { reason } => panic!("{what} was denied: {reason}"),
    }
}

fn denied(outcome: Verdict, what: &str) -> String {
    match outcome {
        Verdict::Denied { reason } => reason,
        Verdict::Completed(_) => panic!("{what} ran without the required decision"),
    }
}

/// 等待一次不该询问用户的调用；停在审批里时给出明确的失败。
async fn run_without_approval(chain: &Chain, call: ToolCall, what: &str) -> Verdict {
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), chain.start(call))
        .await
        .unwrap_or_else(|_| panic!("{what} stopped and waited for a reply"))
        .unwrap();
    verdict(&result)
}

/// SDV for the default mode ask flow on the real Write tool.
/// # Brief
/// A Write without an allow rule stops in the approval plugin, shows the session and call to the
/// user, and writes the file only after a Once reply; the reply is not kept for later calls.
#[tokio::test]
async fn default_mode_writes_a_file_only_after_each_approval() {
    let chain = Chain::mount_tool("write").await;

    let invoking = chain.start(chain.call(
        "Write",
        "call-default-write",
        json!({"file_path": "notes.txt", "content": "hello chain\n"}),
    ));
    let pending = chain.wait_pending().await;
    assert_eq!(pending.session_id.as_deref(), Some("s"));
    assert_eq!(pending.call_id.as_deref(), Some("call-default-write"));
    assert!(
        !invoking.is_finished(),
        "Write reached the filesystem before the reply"
    );
    chain.reply(&pending.id, ReplyChoice::Once).await;
    completed(verdict(&invoking.await.unwrap()), "Write after Once");
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("notes.txt")).unwrap(),
        "hello chain\n"
    );
    assert_no_pending(&chain).await;

    // “允许一次”只对这一次调用有效：同一个文件再写一次仍然要询问。
    let again = chain.start(chain.call(
        "Write",
        "call-default-write-again",
        json!({"file_path": "notes.txt", "content": "second\n"}),
    ));
    let pending = chain.wait_pending().await;
    assert!(!again.is_finished());
    chain.reply(&pending.id, ReplyChoice::Once).await;
    completed(verdict(&again.await.unwrap()), "second Write after Once");
}

/// SDV for a rejected Write on the real Write tool.
/// # Brief
/// A Write stops in the approval plugin; a Reject reply denies the call and leaves the disk unchanged.
#[tokio::test]
async fn rejected_write_leaves_the_disk_unchanged() {
    let chain = Chain::mount_tool("write").await;

    let invoking = chain.start(write_call(&chain, "draft.txt", "new content"));
    let pending = chain.wait_pending().await;
    assert_eq!(pending.call_id.as_deref(), Some("call-write"));
    assert!(!chain.workspace.join("draft.txt").exists());
    chain.reply(&pending.id, ReplyChoice::Reject).await;
    let reason = denied(verdict(&invoking.await.unwrap()), "Write after Reject");
    assert!(!reason.is_empty());
    assert!(!chain.workspace.join("draft.txt").exists());
    assert_no_pending(&chain).await;
}

/// SDV for a rejected Edit on the real Edit tool.
/// # Brief
/// An Edit stops in the approval plugin; a Reject reply denies the call and the file keeps its content.
#[tokio::test]
async fn rejected_edit_keeps_the_file_content() {
    let chain = Chain::mount_tool("edit").await;
    std::fs::write(chain.workspace.join("kept.txt"), "one\ntwo\n").unwrap();

    let invoking = chain.start(chain.call(
        "Edit",
        "call-edit",
        json!({"file_path": "kept.txt", "old_string": "two", "new_string": "THREE"}),
    ));
    let pending = chain.wait_pending().await;
    chain.reply(&pending.id, ReplyChoice::Reject).await;
    denied(verdict(&invoking.await.unwrap()), "Edit after Reject");
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("kept.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert_no_pending(&chain).await;
}

/// SDV for the Always reply on a real tool call.
/// # Brief
/// An Always reply lets the current call run and adds an allow rule for the tool through the settings
/// plugin, so the next call of the same tool finishes without an approval request. The tool is Write:
/// default mode already runs a Read inside the working directory without asking.
#[tokio::test]
async fn always_allow_keeps_the_tool_allowed_for_later_calls() {
    let chain = Chain::mount_tool("write").await;
    std::fs::write(chain.workspace.join("notes.txt"), "kept\n").unwrap();

    let invoking = chain.start(write_call(&chain, "fresh.txt", "always\n"));
    let pending = chain.wait_pending().await;
    chain.reply(&pending.id, ReplyChoice::Always).await;
    completed(verdict(&invoking.await.unwrap()), "Write after Always");
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("fresh.txt")).unwrap(),
        "always\n"
    );

    let later = run_without_approval(
        &chain,
        write_call(&chain, "later.txt", "later\n"),
        "the second Write after Always",
    )
    .await;
    completed(later, "second Write after Always");
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("later.txt")).unwrap(),
        "later\n"
    );
    assert_no_pending(&chain).await;
}

/// SDV for Bash on the public ask waterfall.
/// # Brief
/// A Bash command without a rule asks the user and runs after a Once reply; a content allow rule lets a
/// matching command run without an approval request.
#[tokio::test]
async fn bash_asks_once_and_runs_without_asking_after_a_command_rule() {
    let chain = Chain::mount_tool("bash").await;

    let invoking =
        chain.start(chain.call("Bash", "call-bash", json!({"command": "echo chain-ok"})));
    let pending = chain.wait_pending().await;
    assert_eq!(pending.call_id.as_deref(), Some("call-bash"));
    assert!(!invoking.is_finished());
    chain.reply(&pending.id, ReplyChoice::Once).await;
    let result = completed(verdict(&invoking.await.unwrap()), "Bash after Once");
    assert!(result.content.contains("chain-ok"), "{}", result.content);

    chain
        .add_rule(
            codeagent_plugin_permission::contracts::permission_rules::RuleSpec {
                id: "Session/Bash-echo".into(),
                matcher_id: "command_content".into(),
                behavior: DecisionVote::Allow,
                parameters: json!({"tool": "Bash", "pattern": "echo *"}),
                source: PermissionRuleSource::Session,
            },
        )
        .await;
    let result = completed(
        run_without_approval(
            &chain,
            chain.call(
                "Bash",
                "call-bash-rule",
                json!({"command": "echo chain-rule"}),
            ),
            "Bash with a command allow rule",
        )
        .await,
        "Bash with a command allow rule",
    );
    assert!(result.content.contains("chain-rule"), "{}", result.content);
    assert_no_pending(&chain).await;
}

/// SDV for the danger mark on pending approvals.
/// # Brief
/// A Bash ask whose command runs a code interpreter is marked dangerous; an ordinary command is
/// explicitly marked not dangerous; a Read ask leaves the mark unset.
#[tokio::test]
async fn pending_approvals_carry_the_danger_mark() {
    let chain = Chain::mount_tool("bash").await;

    chain.start(chain.call(
        "Bash",
        "call-python",
        json!({"command": "python -c 'print(1)'"}),
    ));
    let dangerous = chain.wait_pending().await;
    assert_eq!(dangerous.is_danger, Some(true));
    chain.reply(&dangerous.id, ReplyChoice::Reject).await;

    chain.start(chain.call("Bash", "call-echo", json!({"command": "echo plain"})));
    let ordinary = chain.wait_pending().await;
    assert_eq!(ordinary.call_id.as_deref(), Some("call-echo"));
    assert_eq!(ordinary.is_danger, Some(false));
    chain.reply(&ordinary.id, ReplyChoice::Reject).await;
}

/// SDV for the full rule text in the approval message.
/// # Brief
/// When a user ask rule triggers the request, the approval message shows the rule content the user
/// configured, not only the rule ID.
#[tokio::test]
async fn approval_message_shows_the_full_rule() {
    use codeagent_plugin_permission::contracts::permission_rules::RuleSpec;
    use codeagent_plugin_permission_approval::contracts::permission_approval::ReplyChoice;

    let chain = Chain::mount_tool("bash").await;
    chain
        .add_rule(RuleSpec {
            id: "Session/Bash-python".into(),
            matcher_id: "command_content".into(),
            behavior: DecisionVote::Ask,
            parameters: json!({"tool": "Bash", "pattern": "python *"}),
            source: PermissionRuleSource::Session,
        })
        .await;
    chain.start(chain.call(
        "Bash",
        "call-rule",
        json!({"command": "python -c 'print(1)'"}),
    ));
    let pending = chain.wait_pending().await;
    assert_eq!(pending.is_danger, Some(true));
    let detail = chain
        .root
        .get::<codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService>()
        .unwrap()
        .call_async(|service, _| {
            let id = pending.id.clone();
            async move { service.get_permission_ask(id).await }
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        detail
            .presentation
            .message
            .contains("Session/Bash-python | rule: python *"),
        "{}",
        detail.presentation.message
    );
    chain.reply(&pending.id, ReplyChoice::Reject).await;
}

/// SDV for the danger mark carried by the asked event.
/// # Brief
/// The in-process `permission-approval/request.asked` event carries the same danger mark as the
/// pending list.
#[tokio::test]
async fn asked_event_carries_the_danger_mark() {
    use codeagent_plugin_permission_approval::contracts::permission_approval::ReplyChoice;
    use cordis_plugin_sdk::{
        Listener, ListenerOptions, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
    };
    use permission_contracts::events::{
        EventEnvelope, PermissionRequestAsked, PermissionRequestAskedProperties,
    };
    use std::sync::{Arc, Mutex};

    let chain = Chain::mount_tool("bash").await;
    let log: Arc<Mutex<Vec<EventEnvelope<PermissionRequestAskedProperties>>>> = Arc::default();
    let sink = log.clone();
    chain
        .root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("log-asked", move |ctx: PluginRunContext, _: Arc<()>| {
                    let sink = sink.clone();
                    async move {
                        ctx.on::<PermissionRequestAsked>(
                            Listener::observer_sync(move |_, payload| {
                                sink.lock().unwrap().push(payload);
                                Ok(())
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, std::io::Error>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();

    chain.start(chain.call(
        "Bash",
        "call-git-reset",
        json!({"command": "git reset --hard HEAD~1"}),
    ));
    let pending = chain.wait_pending().await;
    assert_eq!(pending.is_danger, Some(true));
    let events = log.lock().unwrap();
    let asked = events
        .iter()
        .find(|event| event.properties.request_id == pending.id)
        .expect("the ask must publish an asked event");
    assert_eq!(asked.properties.is_danger, Some(true));
    chain.reply(&pending.id, ReplyChoice::Reject).await;
}

/// SDV for the built-in deny rules.
/// # Brief
/// A command denied by the built-in safety rules is denied in every permission mode, never reaches the
/// approval plugin, and never runs; bypassPermissions only lifts asks.
#[tokio::test]
async fn builtin_denied_command_is_denied_in_every_mode_without_approval() {
    let chain = Chain::mount_tool("bash").await;
    for mode in [
        "default",
        "plan",
        "acceptEdits",
        "dontAsk",
        "bypassPermissions",
    ] {
        chain.set_mode(mode).await;
        let call = chain.call("Bash", "call-rm", json!({"command": "rm -rf /"}));
        let reason = denied(chain.run(call).await, "rm -rf /");
        assert!(!reason.is_empty(), "rm -rf / in {mode} mode");
        assert_no_pending(&chain).await;
    }
}

/// SDV for plan mode on real tools.
/// # Brief
/// In plan mode the read-only Read runs without approval while Write, Edit and Bash are denied without
/// an approval request; the ExitPlanMode tool switches the session back to its previous mode, after
/// which a write is handed to the user again.
#[tokio::test]
async fn plan_mode_allows_read_only_tools_and_denies_everything_else_without_approval() {
    let chain = Chain::mount_tool("read").await;
    std::fs::write(chain.workspace.join("notes.txt"), "planned\n").unwrap();
    chain.set_mode("plan").await;
    assert_eq!(chain.mode().await, "plan");
    let result = completed(
        run_without_approval(&chain, read_call(&chain, "notes.txt"), "Read in plan mode").await,
        "Read in plan mode",
    );
    assert!(result.content.contains("planned"), "{}", result.content);
    assert_no_pending(&chain).await;

    for (tool, call) in [
        ("write", write_call(&chain, "plan.txt", "x")),
        (
            "edit",
            chain.call(
                "Edit",
                "call-plan-edit",
                json!({"file_path": "notes.txt", "old_string": "a", "new_string": "b"}),
            ),
        ),
        (
            "bash",
            chain.call("Bash", "call-plan-bash", json!({"command": "echo plan"})),
        ),
    ] {
        let chain = Chain::mount_tool(tool).await;
        chain.set_mode("plan").await;
        let reason = denied(chain.run(call).await, tool);
        assert!(
            reason.contains("plan mode"),
            "{tool} in plan mode: {reason}"
        );
        assert_no_pending(&chain).await;
    }

    let chain = Chain::mount_tool("write").await;
    chain.set_mode("plan").await;
    // 退出 plan 模式的工具由权限插件登记，调用它不需要审批。
    chain
        .run(chain.call(EXIT_PLAN_MODE, "call-exit-plan", json!({})))
        .await;
    assert_eq!(chain.mode().await, "default");
    let invoking = chain.start(write_call(&chain, "after-plan.txt", "x"));
    let pending = chain.wait_pending().await;
    chain.reply(&pending.id, ReplyChoice::Once).await;
    completed(
        verdict(&invoking.await.unwrap()),
        "Write after leaving plan mode",
    );
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("after-plan.txt")).unwrap(),
        "x"
    );
}

/// SDV for file tools in acceptEdits mode.
/// # Brief
/// The Write tool declares its target path, so a write inside the working directory runs without
/// approval; a read without an allow rule still asks, and the file is returned after a Once reply.
#[tokio::test]
async fn accept_edits_mode_allows_writes_inside_the_working_directory() {
    let chain = Chain::mount_tool("write").await;
    chain.set_mode("acceptEdits").await;
    completed(
        run_without_approval(
            &chain,
            write_call(&chain, "accepted.txt", "accepted\n"),
            "Write inside the working directory in acceptEdits mode",
        )
        .await,
        "Write inside the working directory in acceptEdits mode",
    );
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("accepted.txt")).unwrap(),
        "accepted\n"
    );
    assert_no_pending(&chain).await;

    std::fs::write(chain.workspace.join("notes.txt"), "still asks\n").unwrap();
    let chain = Chain::mount_tool("read").await;
    chain.set_mode("acceptEdits").await;
    let invoking = chain.start(read_call(&chain, "notes.txt"));
    let pending = chain.wait_pending().await;
    chain.reply(&pending.id, ReplyChoice::Once).await;
    completed(
        verdict(&invoking.await.unwrap()),
        "Read in acceptEdits mode",
    );
}

/// SDV for dontAsk mode on a real tool.
/// # Brief
/// In dontAsk mode a call that would ask the user is denied without creating an approval request.
#[tokio::test]
async fn dont_ask_mode_denies_asks_without_creating_a_request() {
    let chain = Chain::mount_tool("write").await;
    chain.set_mode("dontAsk").await;

    let reason = denied(
        chain.run(write_call(&chain, "never.txt", "x")).await,
        "Write in dontAsk mode",
    );
    assert!(reason.contains("dontAsk"), "{reason}");
    assert!(!chain.workspace.join("never.txt").exists());
    assert_no_pending(&chain).await;
}

/// SDV for bypassPermissions mode on real tools.
/// # Brief
/// In bypassPermissions mode calls that would ask the user run without an approval request.
#[tokio::test]
async fn bypass_permissions_mode_runs_asks_without_approval() {
    let chain = Chain::mount_tool("bash").await;
    chain.set_mode("bypassPermissions").await;
    let result = completed(
        run_without_approval(
            &chain,
            chain.call("Bash", "call-bypass", json!({"command": "echo bypassed"})),
            "Bash in bypassPermissions mode",
        )
        .await,
        "Bash in bypassPermissions mode",
    );
    assert!(result.content.contains("bypassed"), "{}", result.content);
    assert_no_pending(&chain).await;

    let chain = Chain::mount_tool("write").await;
    chain.set_mode("bypassPermissions").await;
    completed(
        run_without_approval(
            &chain,
            write_call(&chain, "bypassed.txt", "bypassed\n"),
            "Write in bypassPermissions mode",
        )
        .await,
        "Write in bypassPermissions mode",
    );
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("bypassed.txt")).unwrap(),
        "bypassed\n"
    );
    assert_no_pending(&chain).await;
}

/// SDV for bypassPermissions mode on paths outside the working directories.
/// # Brief
/// In default mode a Write to a file outside the working directories stops in the approval plugin.
/// In bypassPermissions mode the real Read tool reads that file without an approval request.
#[tokio::test]
async fn bypass_permissions_mode_reads_paths_outside_the_working_directories() {
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("outside.txt");
    let path = file.to_str().unwrap();

    let chain = Chain::mount_tool("write").await;
    let what = "Write outside the working directories in default mode";
    let invoking = chain.start(write_call(&chain, path, "outside\n"));
    let pending = chain.wait_pending().await;
    assert!(!file.exists());
    chain.reply(&pending.id, ReplyChoice::Reject).await;
    denied(verdict(&invoking.await.unwrap()), what);
    assert_no_pending(&chain).await;

    std::fs::write(&file, "outside\n").unwrap();
    let chain = Chain::mount_tool("read").await;
    chain.set_mode("bypassPermissions").await;
    let what = "Read outside the working directories in bypassPermissions mode";
    let result = completed(
        run_without_approval(&chain, read_call(&chain, path), what).await,
        what,
    );
    assert!(result.content.contains("outside"), "{}", result.content);
    assert_no_pending(&chain).await;
}

/// SDV for auto mode with an unsure classifier.
/// # Brief
/// When the classifier cannot decide, auto mode hands the call to the approval plugin, which runs it
/// after a Once reply.
#[tokio::test]
async fn auto_mode_asks_the_user_when_the_classifier_cannot_decide() {
    let chain = mount_tool_with_classifier("write", AutoClassify::Ask).await;
    chain.set_mode("auto").await;

    let invoking = chain.start(write_call(&chain, "auto.txt", "classified\n"));
    let pending = chain.wait_pending().await;
    assert!(!chain.workspace.join("auto.txt").exists());
    chain.reply(&pending.id, ReplyChoice::Once).await;
    completed(
        verdict(&invoking.await.unwrap()),
        "Write after the classifier asked",
    );
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("auto.txt")).unwrap(),
        "classified\n"
    );
}

/// SDV for auto mode with a denying classifier.
/// # Brief
/// The first two calls the classifier denies are denied without an approval request; on the third
/// denial in a row auto mode asks the user instead of denying again.
#[tokio::test]
async fn auto_mode_asks_the_user_after_repeated_classifier_denials() {
    let chain = mount_tool_with_classifier("write", AutoClassify::Deny).await;
    chain.set_mode("auto").await;

    for index in 0..2 {
        denied(
            chain
                .run(chain.call(
                    "Write",
                    &format!("call-auto-deny-{index}"),
                    json!({"file_path": "auto.txt", "content": "x"}),
                ))
                .await,
            "Write denied by the classifier",
        );
        assert_no_pending(&chain).await;
    }

    let invoking = chain.start(chain.call(
        "Write",
        "call-auto-ask",
        json!({"file_path": "auto.txt", "content": "asked\n"}),
    ));
    let pending = chain.wait_pending().await;
    chain.reply(&pending.id, ReplyChoice::Once).await;
    completed(
        verdict(&invoking.await.unwrap()),
        "Write after the denial limit",
    );
}

/// SDV for user rules ahead of mode decisions and approval.
/// # Brief
/// An allow rule lets a tool run without approval in the default mode, and a deny rule stops a tool
/// even in bypassPermissions mode without creating an approval request.
#[tokio::test]
async fn user_rules_decide_before_the_mode_and_the_approval_plugin() {
    let chain = Chain::mount_tool("write").await;
    chain
        .add_rule(Chain::tool_rule("Write", DecisionVote::Allow))
        .await;
    completed(
        run_without_approval(
            &chain,
            write_call(&chain, "allowed.txt", "by rule\n"),
            "Write with an allow rule",
        )
        .await,
        "Write with an allow rule",
    );
    assert_no_pending(&chain).await;

    let chain = Chain::mount_tool("read").await;
    std::fs::write(chain.workspace.join("secret.txt"), "secret\n").unwrap();
    chain
        .add_rule(Chain::tool_rule("Read", DecisionVote::Deny))
        .await;
    chain.set_mode("bypassPermissions").await;
    denied(
        chain.run(read_call(&chain, "secret.txt")).await,
        "Read with a deny rule",
    );
    assert_no_pending(&chain).await;
}

/// SDV for a path outside the working directories.
/// # Brief
/// The file tool no longer owns directory authorization. A Read outside the working directories is
/// decided by the permission module: it asks the user, and only a Once reply lets the file be read.
#[tokio::test]
async fn a_read_outside_the_working_directories_asks_and_runs_only_after_approval() {
    let chain = Chain::mount_tool("read").await;
    let outside = chain.settings_root.join("outside.txt");
    std::fs::write(&outside, "outside\n").unwrap();

    let invoking = chain.start(chain.call("Read", "call-outside", json!({"file_path": outside})));
    let pending = chain.wait_pending().await;
    assert!(
        !invoking.is_finished(),
        "Read reached the file before the reply"
    );
    chain.reply(&pending.id, ReplyChoice::Once).await;
    let result = completed(
        verdict(&invoking.await.unwrap()),
        "Read outside the working directories after Once",
    );
    assert!(result.content.contains("outside"), "{}", result.content);
    assert_no_pending(&chain).await;
}

/// SDV for a missing tool on the same path.
/// # Brief
/// A directory added for the session becomes usable at once. Even with a Read allow rule, a file
/// outside the working directories still asks; after the directory is added the same file runs
/// without an approval request.
#[tokio::test]
async fn a_read_in_an_added_working_directory_runs_without_approval() {
    let chain = Chain::mount_tool("read").await;
    chain
        .add_rule(Chain::tool_rule("Read", DecisionVote::Allow))
        .await;
    let extra = tempfile::tempdir().unwrap();
    let file = extra.path().join("extra.txt");
    std::fs::write(&file, "extra directory\n").unwrap();
    // 目录尚未追加：规则虽然允许 Read，路径安全检查仍把目录外的读取改回询问。
    let before = chain.start(chain.call("Read", "call-before", json!({"file_path": file})));
    let pending = chain.wait_pending().await;
    chain.reply(&pending.id, ReplyChoice::Reject).await;
    denied(
        verdict(&before.await.unwrap()),
        "Read in a directory that is not added yet",
    );

    chain.add_directory(extra.path().to_path_buf()).await;
    let result = completed(
        run_without_approval(
            &chain,
            chain.call("Read", "call-after", json!({"file_path": file})),
            "Read in an added working directory",
        )
        .await,
        "Read in an added working directory",
    );
    assert!(
        result.content.contains("extra directory"),
        "{}",
        result.content
    );
    assert_no_pending(&chain).await;
}

/// SDV for the external directory write rule.
/// # Brief
/// A Write outside the working directories runs without approval in bypassPermissions mode, and an
/// External_directory_write deny rule then stops it without creating an approval request.
#[tokio::test]
async fn an_external_write_rule_denies_outside_writes_even_in_bypass_mode() {
    let chain = Chain::mount_tool("write").await;
    chain.set_mode("bypassPermissions").await;
    let outside = chain.settings_root.join("outside.txt");

    // 默认没有规则：bypass 模式跳过目录检查，目录外的写不产生审批请求。
    let allowed = chain.settings_root.join("allowed.txt");
    let what = "Write outside the working directories in bypassPermissions mode";
    completed(
        run_without_approval(
            &chain,
            write_call(&chain, allowed.to_str().unwrap(), "once\n"),
            what,
        )
        .await,
        what,
    );
    assert_eq!(std::fs::read_to_string(&allowed).unwrap(), "once\n");
    assert_no_pending(&chain).await;

    // 用户显式配置的拒绝规则在 bypass 模式下仍然生效。
    chain
        .add_rule(Chain::tool_rule(
            "External_directory_write",
            DecisionVote::Deny,
        ))
        .await;
    denied(
        chain
            .run(write_call(&chain, outside.to_str().unwrap(), "never\n"))
            .await,
        "Write outside the working directories with a deny rule",
    );
    assert!(!outside.exists(), "a denied write must not create the file");
    assert_no_pending(&chain).await;
}

/// SDV for a missing tool on the same path.
/// # Brief
/// A call for a tool that is not registered is rejected by the tool runtime before any permission check
/// or approval request.
#[tokio::test]
async fn a_call_for_an_unknown_tool_never_reaches_the_permission_or_approval_plugin() {
    let chain = Chain::mount_tool("read").await;
    let result = chain
        .start(chain.call("Teleport", "call-unknown", json!({})))
        .await
        .unwrap();
    assert!(
        result.outcome().is_err(),
        "an unknown tool should not resolve"
    );
    assert_no_pending(&chain).await;
}

/// SDV for a read-only tool without a target path.
/// # Brief
/// A tool that declares ReadOnly and has no subject path, like ToolSearch, touches no file and is
/// not a file operation: in the default mode it runs without an approval request. A call declared
/// Mutating still asks; that case is covered at the permission entry by
/// sdv_read_only_tool_without_a_path_is_allowed.
#[tokio::test]
async fn a_read_only_tool_without_a_path_runs_without_approval() {
    let chain = Chain::mount_tools(PermissionConfig::default(), &[]).await;
    register_pathless_read_only_tool(&chain, "ToolSearch").await;

    let search = chain.call("ToolSearch", "call-search", json!({ "query": "read" }));
    let result = completed(
        run_without_approval(&chain, search, "ToolSearch").await,
        "ToolSearch",
    );
    assert_eq!(result.structured.unwrap()["matches"], json!(["Read"]));
    assert_no_pending(&chain).await;
}

/// SDV for several rewritten tools in one runtime.
/// # Brief
/// Read and Write are mounted together. Each call must be rewritten by its own tool's rewriter, so both
/// a Read and a Write reach the permission check with the right arguments.
#[tokio::test]
#[ignore = "工具运行时把入参改写事件只送给最先登记的改写器：Read 的改写器会去解析 Write 的参数并报错。工具运行时修复后去掉忽略。"]
async fn several_tools_with_input_rewriters_share_one_runtime() {
    let chain = Chain::mount().await;
    std::fs::write(chain.workspace.join("notes.txt"), "together\n").unwrap();
    chain.set_mode("bypassPermissions").await;

    let result = completed(
        run_without_approval(&chain, read_call(&chain, "notes.txt"), "Read next to Write").await,
        "Read next to Write",
    );
    assert!(result.content.contains("together"), "{}", result.content);
    completed(
        run_without_approval(
            &chain,
            write_call(&chain, "together.txt", "together\n"),
            "Write next to Read",
        )
        .await,
        "Write next to Read",
    );
    assert_eq!(
        std::fs::read_to_string(chain.workspace.join("together.txt")).unwrap(),
        "together\n"
    );
}
