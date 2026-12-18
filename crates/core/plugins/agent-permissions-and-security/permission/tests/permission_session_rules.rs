//! 会话级规则：只保存在内存里，按会话 ID 生效，增删查不经过规则存储。
//! 这里直接使用会话规则的增删查入口，并通过已挂载的插件验证规则变更事件和会话结束时的清理；
//! 三个规则接口按来源分发、会话 ID 的校验以及与配置规则合并查询，需要配置模块，
//! 在审批插件的 permission_settings_integration.rs 里验证。
use codeagent_plugin_permission::contracts::permission::PermissionFuture;
use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::permission_rules::{
    PermissionRuleSource, PermissionRuleValue, RuleBehavior, RuleChange, RuleManagement, RuleScope,
    RuleSetView, RuleSpec, RuleStore,
};
use codeagent_plugin_permission::contracts::services::permission::CordisGetPermissionRuleMatcher;
use codeagent_plugin_permission::contracts::services::permission::events::*;
use codeagent_plugin_permission::permission_rules::{
    EditSessionPermissionRules, EvaluatePermissionRules, GetPermissionRuleMatcherWithDefaults,
    ManagePermissionRules, MemoryRuleStore, session_rule_scope,
};
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::session::{SessionCloseReason, SessionClosedPayload};
use cordis_plugin_sdk::Runtime;
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

/// 把事件内容记录下来的监听器。
type Log<T> = Arc<Mutex<Vec<T>>>;
fn log<T: Send + 'static>() -> (Log<T>, Arc<dyn Fn(T) + Send + Sync>) {
    let log: Log<T> = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    (
        log.clone(),
        Arc::new(move |payload: T| sink.lock().unwrap().push(payload)),
    )
}

/// 挂载一个把事件内容记录下来的监听插件。
async fn listen<
    T: Clone + Send + Sync + 'static,
    E: cordis_plugin_sdk::Event<Args = T, Output = ()>,
>(
    root: &cordis_plugin_sdk::Context,
    sink: Arc<dyn Fn(T) + Send + Sync>,
) {
    use cordis_plugin_sdk::{
        Listener, ListenerOptions, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
    };
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new("log-events", move |ctx: PluginRunContext, _: Arc<()>| {
                let sink = sink.clone();
                async move {
                    ctx.on::<E>(
                        Listener::observer_sync(move |_, payload: T| {
                            sink(payload);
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
}

/// 取出已记录的事件。
fn take<T>(log: &Log<T>) -> Vec<T> {
    std::mem::take(&mut log.lock().unwrap())
}

/// 通过权限插件的规则管理服务向会话加入一条拒绝 read 的规则。
async fn deny_read_in_session(root: &cordis_plugin_sdk::Context, session: &str) {
    let rules = root
        .get::<codeagent_plugin_permission::contracts::services::permission_rules::RuleManagementService>()
        .unwrap();
    rules
        .call_async(move |s, _| async move {
            s.update_permission_rules(
                session_rule_scope(session),
                0,
                vec![RuleChange::Add(RuleSpec {
                    id: "Session/read".into(),
                    matcher_id: "tool_name_equals".into(),
                    behavior: DecisionVote::Deny,
                    parameters: json!({"name": "read"}),
                    source: PermissionRuleSource::Session,
                })],
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
}

/// 读取会话规则当前的版本号；没有规则时为 0。
async fn session_revision(root: &cordis_plugin_sdk::Context, session: &str) -> u64 {
    let rules = root
        .get::<codeagent_plugin_permission::contracts::services::permission_rules::RuleManagementService>()
        .unwrap();
    rules
        .call_async(
            move |s, _| async move { s.get_permission_rules(session_rule_scope(session)).await },
        )
        .await
        .unwrap()
        .unwrap()
        .revision
}

/// SDV for the rules_updated event of session rules.
/// # Brief
/// Changing a session's rules through the mounted permission plugin emits permission.rules_updated
/// with the session id and the rules grouped under the session source.
#[tokio::test]
async fn sdv_session_rules_updated_event() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (log, sink) = log::<EventEnvelope<PermissionRulesUpdatedProperties>>();
    listen::<_, PermissionRulesUpdated>(&root, sink).await;
    let permission = root
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_permission::PermissionEvaluatePlugin,
                codeagent_plugin_permission::PermissionConfig::default(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    // 插件启动时加载内置规则和工作区规则的事件不属于会话。
    take(&log);

    deny_read_in_session(&root, "s").await;
    let events = take(&log);
    let last = events.last().expect("rules_updated event");
    // 会话级规则归属会话，会话标识在事件外层。
    assert_eq!(last.session_id.as_deref(), Some("s"));
    assert!(last.properties.revision >= 1);
    assert_eq!(
        last.properties
            .deny_rules
            .get("session")
            .map(|r| r.as_slice()),
        Some(&["read".to_owned()][..])
    );

    permission.dispose().await.unwrap();
}

/// SDV for the silence of process-scoped rule changes.
/// # Brief
/// The plugin loads its builtin rules into the process scope at startup; a rule change without
/// a session or a workspace emits no rules_updated event, keeping the old public projection's
/// silence for process-level facts.
#[tokio::test]
async fn sdv_process_scoped_rule_changes_stay_silent() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (log, sink) = log::<EventEnvelope<PermissionRulesUpdatedProperties>>();
    listen::<_, PermissionRulesUpdated>(&root, sink).await;
    let permission = root
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_permission::PermissionEvaluatePlugin,
                codeagent_plugin_permission::PermissionConfig::default(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    // 内置规则按进程作用域加载：没有会话归属的事实不发事件。
    assert!(
        take(&log).is_empty(),
        "the process-scoped builtin rule load emits no rules event"
    );

    permission.dispose().await.unwrap();
}

/// SDV for clearing session rules when the session closes.
/// # Brief
/// After the session module reports a session as closed the permission plugin drops that session's
/// rules, so a later rule for the same session id starts from version one.
#[tokio::test]
async fn sdv_session_rules_cleared_on_session_closed() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let permission = root
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_permission::PermissionEvaluatePlugin,
                codeagent_plugin_permission::PermissionConfig::default(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    deny_read_in_session(&root, "s").await;
    deny_read_in_session(&root, "other").await;
    assert_eq!(session_revision(&root, "s").await, 1);

    root.emit::<SessionClosedEvent>(
        EventEnvelope::new(
            "00000000-0000-7000-8000-000000000000",
            "test",
            "1970-01-01T00:00:00.000Z",
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::UserRequest,
                parent_session_id: None,
                parent_type: None,
            },
        )
        .with_session_id("s"),
    )
    .unwrap();
    // 监听器异步执行：等到该会话的规则被清除为止。
    for _ in 0..100 {
        if session_revision(&root, "s").await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(session_revision(&root, "s").await, 0);
    // 其他会话的规则不受影响。
    assert_eq!(session_revision(&root, "other").await, 1);

    permission.dispose().await.unwrap();
}

/// 记录规则存储被访问次数的存储：会话级规则不应该访问它。
#[derive(Default)]
struct RecordingStore {
    data: MemoryRuleStore,
    loads: AtomicUsize,
    commits: AtomicUsize,
}
impl RuleStore for RecordingStore {
    fn load(&self, scope: RuleScope) -> PermissionFuture<'_, RuleSetView> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.data.load(scope)
    }
    fn commit(
        &self,
        scope: RuleScope,
        expected: u64,
        next: RuleSetView,
    ) -> PermissionFuture<'_, ()> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.data.commit(scope, expected, next)
    }
}

/// 始终返回版本冲突的规则存储，用来验证重试次数有上限。
struct Conflicting;
impl RuleManagement for Conflicting {
    fn get_permission_rules(&self, _: RuleScope) -> PermissionFuture<'_, RuleSetView> {
        Box::pin(async { Ok(RuleSetView::default()) })
    }
    fn update_permission_rules(
        &self,
        _: RuleScope,
        _: u64,
        _: Vec<RuleChange>,
    ) -> PermissionFuture<'_, u64> {
        Box::pin(async { Err(PermissionError::RevisionConflict) })
    }
    fn reload_permission_rules(&self, _: RuleScope, _: u64) -> PermissionFuture<'_, u64> {
        Box::pin(async { Err(PermissionError::RevisionConflict) })
    }
}

/// 某次工具调用的判断资料；会话、主体和工作区由调用方指定。
fn evaluation(subject: &str, workspace: Option<&str>, session: &str) -> Evaluation {
    Evaluation {
        request: FrozenToolCall {
            scope: EvaluationScope {
                subject: subject.into(),
                workspace: workspace.map(str::to_owned),
                session: session.into(),
                    run: None,
            },
            turn_id: "t".into(),
            tool_use_id: "u".into(),
            tool_name: "read".into(),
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

/// 规则判断得到的意见。
async fn vote(
    policy: &EvaluatePermissionRules,
    subject: &str,
    workspace: Option<&str>,
    session: &str,
) -> Result<DecisionVote, PermissionError> {
    Ok(policy
        .evaluate(&evaluation(subject, workspace, session))
        .await?
        .vote)
}

fn value(tool: &str) -> PermissionRuleValue {
    PermissionRuleValue {
        tool_name: tool.into(),
        rule_content: None,
    }
}

/// 带访问记录的规则存储，以及使用它的会话规则增删查入口和规则检查项。
struct Harness {
    store: Arc<RecordingStore>,
    editor: EditSessionPermissionRules,
    policy: EvaluatePermissionRules,
    rules: Arc<ManagePermissionRules>,
}
fn harness() -> Harness {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let matchers = Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
        CordisGetPermissionRuleMatcher(runtime.context()),
    )));
    let store = Arc::new(RecordingStore::default());
    let rules = Arc::new(ManagePermissionRules::new(store.clone(), matchers));
    Harness {
        editor: EditSessionPermissionRules::new(rules.clone()),
        policy: EvaluatePermissionRules::new(rules.clone()),
        rules,
        store,
    }
}

/// SDV for session rules kept only in memory.
/// # Brief
/// Session rules added through the rule API take effect for the session at once whatever the caller
/// subject is, never reach the rule store, and are not visible to other sessions.
#[tokio::test]
async fn sdv_session_rules_are_memory_only() {
    let h = harness();
    let added = h
        .editor
        .add_permission_rule("session-1", RuleBehavior::Deny, value("read"))
        .await
        .unwrap();
    assert_eq!(added.source, "session");
    assert_eq!(added.rule_behavior, RuleBehavior::Deny);
    assert_eq!(added.rule_value.tool_name, "read");
    assert_eq!(added.raw_rule_string, "read");
    assert!(added.editable);
    // 同一条规则再加一次不会重复添加。
    h.editor
        .add_permission_rule("session-1", RuleBehavior::Deny, value("read"))
        .await
        .unwrap();
    assert_eq!(
        h.rules
            .get_permission_rules(session_rule_scope("session-1"))
            .await
            .unwrap()
            .rules
            .len(),
        1
    );

    // 规则只按会话 ID 生效：同一个会话换个主体和工作区仍然命中，别的会话不受影响。
    assert_eq!(
        vote(&h.policy, "alice", Some("w"), "session-1")
            .await
            .unwrap(),
        DecisionVote::Deny
    );
    assert_eq!(
        vote(&h.policy, "bob", None, "session-1").await.unwrap(),
        DecisionVote::Deny
    );
    assert_eq!(
        vote(&h.policy, "alice", Some("w"), "session-2")
            .await
            .unwrap(),
        DecisionVote::Ask
    );
    // 会话级规则只写内存：增删查没有读写规则存储。
    assert_eq!(h.store.commits.load(Ordering::SeqCst), 0);
    // 规则检查项只从规则存储读取进程级规则，会话级规则来自内存。
    assert_eq!(h.store.loads.load(Ordering::SeqCst), 1);
}

/// SDV for listing session rules.
/// # Brief
/// list returns the session rules with their behavior filter and nothing for an empty session.
#[tokio::test]
async fn sdv_session_rules_list() {
    let h = harness();
    for (tool, behavior) in [
        ("a", RuleBehavior::Allow),
        ("b", RuleBehavior::Deny),
        ("c", RuleBehavior::Ask),
    ] {
        h.editor
            .add_permission_rule("session-1", behavior, value(tool))
            .await
            .unwrap();
    }
    let listed = h
        .editor
        .list_permission_rules("session-1", None)
        .await
        .unwrap();
    assert_eq!(listed.len(), 3);
    assert!(listed.iter().all(|rule| rule.source == "session"));
    let denied = h
        .editor
        .list_permission_rules("session-1", Some(RuleBehavior::Deny))
        .await
        .unwrap();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].rule_behavior, RuleBehavior::Deny);
    assert_eq!(denied[0].raw_rule_string, "b");

    // 同一条规则换一种行为再添加：规则只保留一条，行为改为新的。
    h.editor
        .add_permission_rule("session-1", RuleBehavior::Allow, value("b"))
        .await
        .unwrap();
    let changed = h
        .editor
        .list_permission_rules("session-1", Some(RuleBehavior::Deny))
        .await
        .unwrap();
    assert!(changed.is_empty());
    assert_eq!(
        h.rules
            .get_permission_rules(session_rule_scope("session-1"))
            .await
            .unwrap()
            .rules
            .len(),
        3
    );
    assert!(
        h.editor
            .list_permission_rules("session-2", None)
            .await
            .unwrap()
            .is_empty()
    );
}

/// SDV for idempotent add and exact delete of session rules.
/// # Brief
/// Deleting needs the same behavior and raw string, and a second delete reports the rule as
/// missing.
#[tokio::test]
async fn sdv_session_rule_add_delete() {
    let h = harness();
    let content = PermissionRuleValue {
        tool_name: "Bash".into(),
        rule_content: Some("git status".into()),
    };
    h.editor
        .add_permission_rule("session-1", RuleBehavior::Allow, content.clone())
        .await
        .unwrap();

    // 行为不同或原始字符串不同都找不到规则。
    for (behavior, raw) in [
        (RuleBehavior::Deny, "Bash(git status)"),
        (RuleBehavior::Allow, "Bash(git )status)"),
    ] {
        let missing = h
            .editor
            .delete_permission_rule("session-1", behavior, raw)
            .await
            .unwrap_err();
        assert!(matches!(missing, PermissionError::RuleNotFound(_)));
        assert_eq!(missing.http_status(), 404);
    }
    assert!(
        h.editor
            .delete_permission_rule("session-1", RuleBehavior::Allow, "Bash(git status)")
            .await
            .unwrap()
    );
    assert!(
        h.rules
            .get_permission_rules(session_rule_scope("session-1"))
            .await
            .unwrap()
            .rules
            .is_empty()
    );
    let missing = h
        .editor
        .delete_permission_rule("session-1", RuleBehavior::Allow, "Bash(git status)")
        .await
        .unwrap_err();
    assert!(matches!(missing, PermissionError::RuleNotFound(_)));
}

/// SDV for rejecting malformed session rules.
/// # Brief
/// A rule that cannot be parsed is rejected and leaves the session rules and the rule store
/// untouched.
#[tokio::test]
async fn sdv_session_rule_malformed() {
    let h = harness();
    for rule_value in [
        value(""),
        PermissionRuleValue {
            tool_name: "Unknown".into(),
            rule_content: Some("content".into()),
        },
    ] {
        let error = h
            .editor
            .add_permission_rule("session-1", RuleBehavior::Allow, rule_value)
            .await
            .unwrap_err();
        assert!(
            matches!(error, PermissionError::InvalidRequest(_)),
            "{error:?}"
        );
        assert_eq!(error.http_status(), 400);
    }
    assert!(
        h.rules
            .get_permission_rules(session_rule_scope("session-1"))
            .await
            .unwrap()
            .rules
            .is_empty()
    );
    assert_eq!(h.store.commits.load(Ordering::SeqCst), 0);
}

/// SDV for session rules written through the low-level rule service.
/// # Brief
/// A rule written with a scope that carries a session id is stored by session id: it is read back
/// through any scope of the same session and is not visible to other sessions.
#[tokio::test]
async fn sdv_session_scope_is_normalized() {
    let h = harness();
    let rule = RuleSpec {
        id: "Session/Ordinary".into(),
        matcher_id: "tool_name_equals".into(),
        behavior: DecisionVote::Deny,
        parameters: json!({"name": "read"}),
        source: PermissionRuleSource::Session,
    };
    h.rules
        .update_permission_rules(
            evaluation("alice", Some("w"), "session-1").request.scope,
            0,
            vec![RuleChange::Add(rule)],
        )
        .await
        .unwrap();
    let same = EvaluationScope {
        subject: "bob".into(),
        workspace: None,
        session: "session-1".into(),
        run: None,
    };
    assert_eq!(
        h.rules
            .get_permission_rules(same)
            .await
            .unwrap()
            .rules
            .len(),
        1
    );
    assert_eq!(
        h.rules
            .get_permission_rules(session_rule_scope("session-1"))
            .await
            .unwrap()
            .revision,
        1
    );
    assert!(
        h.rules
            .get_permission_rules(session_rule_scope("session-2"))
            .await
            .unwrap()
            .rules
            .is_empty()
    );
    assert_eq!(h.store.commits.load(Ordering::SeqCst), 0);
    assert_eq!(
        vote(&h.policy, "bob", None, "session-1").await.unwrap(),
        DecisionVote::Deny
    );
}

/// SDV for concurrent session rule writers.
/// # Brief
/// Rules added to the same session at the same time are all kept; a store that keeps conflicting
/// makes the add fail with a revision conflict instead of looping forever.
#[tokio::test]
async fn sdv_session_rule_concurrent_add() {
    let h = harness();
    let mut adds = Vec::new();
    for tool in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let editor = &h.editor;
        adds.push(async move {
            editor
                .add_permission_rule("session-1", RuleBehavior::Deny, value(tool))
                .await
        });
    }
    for added in futures_util::future::join_all(adds).await {
        added.unwrap();
    }
    assert_eq!(
        h.rules
            .get_permission_rules(session_rule_scope("session-1"))
            .await
            .unwrap()
            .rules
            .len(),
        8
    );

    let editor = EditSessionPermissionRules::new(Arc::new(Conflicting));
    assert!(matches!(
        editor
            .add_permission_rule("session-1", RuleBehavior::Deny, value("read"))
            .await,
        Err(PermissionError::RevisionConflict)
    ));
}

/// SDV for clearing session rules when the session ends.
/// # Brief
/// Removing a session drops its rules and version so a later rule starts from version one, and the
/// rule check no longer sees the removed rule.
#[tokio::test]
async fn sdv_session_rules_removed_with_session() {
    let h = harness();
    h.editor
        .add_permission_rule("session-1", RuleBehavior::Deny, value("read"))
        .await
        .unwrap();
    assert_eq!(
        vote(&h.policy, "alice", None, "session-1").await.unwrap(),
        DecisionVote::Deny
    );
    h.rules.remove_session_rules("session-1").await.unwrap();
    // 没有规则的会话也可以清除。
    h.rules.remove_session_rules("session-1").await.unwrap();
    assert_eq!(
        vote(&h.policy, "alice", None, "session-1").await.unwrap(),
        DecisionVote::Ask
    );
    assert_eq!(
        h.rules
            .get_permission_rules(session_rule_scope("session-1"))
            .await
            .unwrap()
            .revision,
        0
    );
}
