//! 审批部分的行为测试：超时、连续超时提示、级联拒绝和“始终允许”的两种效果。
pub mod support;
use codeagent_plugin_permission::contracts::permission::{
    DecisionVote, PermissionError, PermissionFuture,
};
use codeagent_plugin_permission::contracts::permission_rules::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, DeletePermissionRuleRequest,
    EditPermissionRules, ListPermissionRulesQuery, PermissionRuleItem, PermissionRuleSource,
    RuleChange, RuleManagement, RuleSpec,
};
use codeagent_plugin_permission::contracts::services::permission_rules::{
    EditPermissionRulesService, RuleManagementService,
};
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{
    ApprovalConfig, ApprovalLimits, PermissionApprovalPlugin,
    permission_approval_effects::SettingsRuleGrantEffect,
};
use cordis_plugin_sdk::{
    Context, FiberHandle, PluginRunContext, PreparedPlugin, ServiceRef, sdk::FunctionPlugin,
};
use serde_json::json;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::permission_approval::{TestClock, TestManager, reply, request};
use support::permission_evaluate::runtime;

struct NeverCancelled;
impl EffectCancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}
fn signal() -> EffectSignal {
    Arc::new(NeverCancelled)
}
/// 规则编辑服务的宿主插件；保持到进程结束，让被测插件能取到服务。
static EDITOR_HOSTS: Mutex<Vec<FiberHandle>> = Mutex::new(Vec::new());

async fn mount_with(
    root: &Context,
    limits: ApprovalLimits,
    editor: Option<Arc<dyn EditPermissionRules>>,
    builtin_effects: bool,
) -> (FiberHandle, Arc<TestClock>, TestManager) {
    if let Some(editor) = editor {
        let host = root
            .spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new("rule-editor", move |ctx: PluginRunContext, _: Arc<()>| {
                        let editor = editor.clone();
                        async move {
                            ctx.provide(Arc::new(EditPermissionRulesService::new(editor)))
                                .map_err(std::io::Error::other)?;
                            Ok::<(), std::io::Error>(())
                        }
                    }),
                    (),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        EDITOR_HOSTS.lock().unwrap().push(host);
    }
    support::session::mount(root).await;
    let clock = Arc::new(TestClock::default());
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                PermissionApprovalPlugin,
                ApprovalConfig {
                    clock: clock.clone(),
                    limits,
                    register_builtin_effects: builtin_effects,
                    ..ApprovalConfig::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let manager = TestManager(root.get::<PermissionApprovalService>().unwrap());
    (owner, clock, manager)
}

async fn create(m: &TestManager, key: &str) -> String {
    m.create_permission_ask(request(key))
        .await
        .unwrap()
        .request
        .id
}

async fn state(m: &TestManager, id: &str) -> AskRequestView {
    m.get_permission_ask(id.to_owned()).await.unwrap()
}

/// SDV for the unset timeout.
/// # Brief
/// Without a configured timeout a request stays pending far beyond the old 120 seconds.
#[tokio::test]
async fn sdv_approval_no_timeout() {
    let rt = runtime();
    let (owner, clock, m) = mount_with(&rt.context(), ApprovalLimits::default(), None, false).await;
    let id = create(&m, "k").await;
    clock.advance(200_000);
    assert_eq!(state(&m, &id).await.state, AskState::Pending);
    // 配置为 0 也表示永不超时。
    let mut zero = request("zero");
    zero.timeout = Some(Duration::ZERO);
    let zero = m.create_permission_ask(zero).await.unwrap().request.id;
    clock.advance(200_000);
    assert_eq!(state(&m, &zero).await.state, AskState::Pending);
    owner.dispose().await.unwrap();
}

/// SDV for the configured timeout.
/// # Brief
/// A configured timeout expires the request and the wait result is the expired state.
#[tokio::test]
async fn sdv_approval_timeout() {
    let rt = runtime();
    let limits = ApprovalLimits {
        default_timeout: Some(Duration::from_secs(5)),
        ..ApprovalLimits::default()
    };
    let (owner, clock, m) = mount_with(&rt.context(), limits, None, false).await;
    let id = create(&m, "k").await;
    clock.advance(4_999);
    assert_eq!(state(&m, &id).await.state, AskState::Pending);
    clock.advance(1);
    let waited = m.wait_permission_approval(id.clone()).await.unwrap();
    assert_eq!(waited.state, AskState::Expired);
    assert!(matches!(
        m.reply_permission_approval(reply(&id, "late", ReplyChoice::Once))
            .await,
        Err(ApprovalError::AlreadyFinalized(AskState::Expired))
    ));
    owner.dispose().await.unwrap();
}

/// SDV for the unattended timeout hint.
/// # Brief
/// The fifth consecutive timeout carries a hint; a normal reply resets the streak.
#[tokio::test]
async fn sdv_approval_timeout_streak() {
    let rt = runtime();
    let limits = ApprovalLimits {
        default_timeout: Some(Duration::from_secs(5)),
        ..ApprovalLimits::default()
    };
    let (owner, clock, m) = mount_with(&rt.context(), limits, None, false).await;
    for streak in 1..=5 {
        let id = create(&m, &format!("t{streak}")).await;
        clock.advance(5_000);
        let waited = m.wait_permission_approval(id).await.unwrap();
        assert_eq!(waited.state, AskState::Expired);
        assert_eq!(waited.notes.len(), usize::from(streak == 5), "{streak}");
    }
    // 用户正常回复后连续计数清零。
    let answered = create(&m, "answered").await;
    m.reply_permission_approval(reply(&answered, "r", ReplyChoice::Once))
        .await
        .unwrap();
    let id = create(&m, "after").await;
    clock.advance(5_000);
    let waited = m.wait_permission_approval(id).await.unwrap();
    assert!(waited.notes.is_empty());
    owner.dispose().await.unwrap();
}

/// SDV for cascading rejections.
/// # Brief
/// Rejecting one request cancels the other pending requests in the same scope and records the cause.
#[tokio::test]
async fn sdv_approval_reject_cascade() {
    let rt = runtime();
    let (owner, _, m) = mount_with(&rt.context(), ApprovalLimits::default(), None, false).await;
    let first = create(&m, "a").await;
    let second = create(&m, "b").await;
    let third = create(&m, "c").await;
    m.reply_permission_approval(reply(&second, "r", ReplyChoice::Reject))
        .await
        .unwrap();
    assert_eq!(state(&m, &second).await.state, AskState::Rejected);
    for id in [&first, &third] {
        let view = m.wait_permission_approval(id.clone()).await.unwrap();
        assert_eq!(view.state, AskState::Cancelled);
        assert_eq!(view.cancelled_by.as_deref(), Some(second.as_str()));
    }
    // 对已经结束的请求再次拒绝不会改变它的状态。
    assert!(matches!(
        m.reply_permission_approval(reply(&first, "again", ReplyChoice::Reject))
            .await,
        Err(ApprovalError::AlreadyFinalized(AskState::Cancelled))
    ));
    owner.dispose().await.unwrap();
}

/// SDV for isolated approvals.
/// # Brief
/// Approving one request leaves the other pending requests untouched.
#[tokio::test]
async fn sdv_approval_once_isolated() {
    let rt = runtime();
    let (owner, _, m) = mount_with(&rt.context(), ApprovalLimits::default(), None, false).await;
    let first = create(&m, "a").await;
    let second = create(&m, "b").await;
    m.reply_permission_approval(reply(&first, "r", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(state(&m, &first).await.state, AskState::Approved);
    assert_eq!(state(&m, &second).await.state, AskState::Pending);
    assert_eq!(state(&m, &second).await.cancelled_by, None);
    owner.dispose().await.unwrap();
}

/// 记录“始终允许”写入的规则；可以模拟写入失败。
#[derive(Default)]
struct RecordingEditor {
    calls: Mutex<Vec<(String, Option<String>, String)>>,
    fail: Option<&'static str>,
}
fn unsupported<T>() -> PermissionFuture<'static, T> {
    Box::pin(async { Err(PermissionError::InvalidRequest("not supported".into())) })
}
impl EditPermissionRules for RecordingEditor {
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
        Box::pin(async move {
            if let Some(reason) = self.fail {
                return Err(PermissionError::InvalidRequest(reason.into()));
            }
            let raw_rule_string = request.rule_value.raw_rule();
            self.calls
                .lock()
                .map_err(|_| PermissionError::StoreFailure("poisoned".into()))?
                .push((
                    format!("{:?}", request.source),
                    request.directory.clone(),
                    raw_rule_string.clone(),
                ));
            Ok(AddPermissionRuleReceipt {
                success: true,
                rule: PermissionRuleItem {
                    source: format!("{:?}", request.source),
                    rule_behavior: request.behavior,
                    rule_value: request.rule_value,
                    raw_rule_string,
                    editable: true,
                },
            })
        })
    }
    fn delete_permission_rule(&self, _: DeletePermissionRuleRequest) -> PermissionFuture<'_, bool> {
        unsupported()
    }
    fn list_permission_rules(
        &self,
        _: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
        unsupported()
    }
}

fn settings_plan() -> AlwaysAuthorizationPlan {
    AlwaysAuthorizationPlan {
        handler_id: "settings_rule_grant".into(),
        plan_schema: "settings-rule-grant/v1".into(),
        parameters: json!({
            "scope": support::permission_evaluate::scope(),
            "expected_revision": 0,
            "source": "localSettings",
            "directory": "/work/project",
            "rules": [{"id": "always-read", "matcher_id": "tool_name_equals", "behavior": "Allow", "parameters": {"name": "Read"}}]
        }),
        authorization_summary: "Always allow Read".into(),
    }
}

/// SDV for the settings rule grant effect.
/// # Brief
/// The effect hands the frozen rules to the rule editor, which writes settings and refreshes memory;
/// without an editor it is not applied, and a refused write is reported as not applied.
#[tokio::test]
async fn sdv_approval_always_effects() {
    let rt = runtime();
    let editor = Arc::new(RecordingEditor::default());
    let (_editor_host, _, _) = mount_with(
        &rt.context(),
        ApprovalLimits::default(),
        Some(editor.clone()),
        false,
    )
    .await;
    let handler = SettingsRuleGrantEffect::new(Some(rt.context().clone()));
    let r = request("k");
    let plan = settings_plan();
    handler.validate(&plan, &r).await.unwrap();
    let outcome = handler
        .apply("effect".into(), &plan, signal())
        .await
        .unwrap();
    assert!(matches!(outcome, EffectApplyOutcome::Applied(_)));
    assert_eq!(
        editor.calls.lock().unwrap().as_slice(),
        [(
            "LocalSettings".to_owned(),
            Some("/work/project".to_owned()),
            "Read".to_owned()
        )]
    );
    let without = SettingsRuleGrantEffect::new(None);
    assert!(matches!(
        without
            .apply("effect".into(), &plan, signal())
            .await
            .unwrap(),
        EffectApplyOutcome::NotApplied(_)
    ));
    // 被拒绝的写入放在另一个运行时里，避免和上面记录用的规则编辑服务冲突。
    let refused_rt = runtime();
    let refused = Arc::new(RecordingEditor {
        fail: Some("refused"),
        ..RecordingEditor::default()
    });
    let (refused_host, _, _) = mount_with(
        &refused_rt.context(),
        ApprovalLimits::default(),
        Some(refused),
        false,
    )
    .await;
    let handler = SettingsRuleGrantEffect::new(Some(refused_rt.context().clone()));
    assert!(matches!(
        handler
            .apply("effect".into(), &plan, signal())
            .await
            .unwrap(),
        EffectApplyOutcome::NotApplied(_)
    ));
    refused_host.dispose().await.unwrap();
}

/// SDV for an Always grant that later satisfies the rule check.
/// # Brief
/// An Always reply runs the settings rule effect through the rule editor registered by the plugin;
/// once the rule is in memory the next evaluation of the same tool allows it.
#[tokio::test]
async fn sdv_approval_always_rule_applies() {
    /// 只把规则写进内存的规则编辑替身，用来验证“始终允许”到规则生效的链路。
    struct MemoryEditor(ServiceRef<RuleManagementService>);
    impl EditPermissionRules for MemoryEditor {
        fn add_permission_rule(
            &self,
            request: AddPermissionRuleRequest,
        ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
            let rules = self.0.clone();
            Box::pin(async move {
                rules
                    .call_async(|s, _| async move {
                        let scope = support::permission_evaluate::scope();
                        let current = s.get_permission_rules(scope.clone()).await?;
                        s.update_permission_rules(
                            scope,
                            current.revision,
                            vec![RuleChange::Add(RuleSpec {
                                id: "granted".into(),
                                matcher_id: "tool_name_equals".into(),
                                behavior: DecisionVote::Allow,
                                parameters: json!({"name": "granted-tool"}),
                                source: PermissionRuleSource::LocalSettings,
                            })],
                        )
                        .await
                    })
                    .await
                    .map_err(|error| PermissionError::StoreFailure(error.to_string()))??;
                Ok(AddPermissionRuleReceipt {
                    success: true,
                    rule: PermissionRuleItem {
                        source: "localSettings".into(),
                        rule_behavior: request.behavior,
                        raw_rule_string: request.rule_value.raw_rule(),
                        rule_value: request.rule_value,
                        editable: true,
                    },
                })
            })
        }
        fn delete_permission_rule(
            &self,
            _: DeletePermissionRuleRequest,
        ) -> PermissionFuture<'_, bool> {
            unsupported()
        }
        fn list_permission_rules(
            &self,
            _: ListPermissionRulesQuery,
        ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
            unsupported()
        }
    }
    let rt = runtime();
    let root = rt.context();
    support::session::mount(&root).await;
    let permission = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "default").await;
    let editor = Arc::new(MemoryEditor(root.get::<RuleManagementService>().unwrap()));
    let (owner, _, m) = mount_with(&root, ApprovalLimits::default(), Some(editor), true).await;
    let plan = AlwaysAuthorizationPlan {
        handler_id: "settings_rule_grant".into(),
        plan_schema: "settings-rule-grant/v1".into(),
        parameters: json!({"scope":support::permission_evaluate::scope(),"expected_revision":0,"source":"localSettings","rules":[{"id":"granted","matcher_id":"tool_name_equals","behavior":"Allow","parameters":{"name":"granted-tool"}}]}),
        authorization_summary: "Always allow granted-tool".into(),
    };
    let mut r = request("k");
    r.always_plan = Some(plan);
    let id = m.create_permission_ask(r).await.unwrap().request.id;
    m.reply_permission_approval(reply(&id, "always", ReplyChoice::Always))
        .await
        .unwrap();
    let waited = m.wait_permission_approval(id).await.unwrap();
    assert_eq!(waited.state, AskState::Approved);
    assert!(
        matches!(waited.effect_state, AlwaysEffectState::Applied { .. }),
        "{waited:?}"
    );
    let config = codeagent_plugin_permission::PermissionConfig::default();
    let before = support::permission_evaluate::evaluate_request(
        &root,
        config.clone(),
        support::permission_evaluate::request("other-tool", json!({})),
    )
    .await
    .unwrap();
    assert!(matches!(
        before,
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Ask(_)
    ));
    let after = support::permission_evaluate::evaluate_request(
        &root,
        config,
        support::permission_evaluate::request("granted-tool", json!({})),
    )
    .await
    .unwrap();
    assert!(matches!(
        after,
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Allow { .. }
    ));
    owner.dispose().await.unwrap();
    permission.dispose().await.unwrap();
}

/// SDV for a failed long-term effect.
/// # Brief
/// When the settings write fails the approval still holds and reports that the long-term grant was not applied.
#[tokio::test]
async fn sdv_approval_effect_failure() {
    let rt = runtime();
    let editor = Arc::new(RecordingEditor {
        fail: Some("refused"),
        ..RecordingEditor::default()
    });
    let (owner, _, m) =
        mount_with(&rt.context(), ApprovalLimits::default(), Some(editor), true).await;
    let mut r = request("k");
    r.always_plan = Some(settings_plan());
    let id = m.create_permission_ask(r).await.unwrap().request.id;
    m.reply_permission_approval(reply(&id, "always", ReplyChoice::Always))
        .await
        .unwrap();
    let waited = m.wait_permission_approval(id).await.unwrap();
    assert_eq!(waited.state, AskState::Approved);
    assert!(matches!(
        waited.effect_state,
        AlwaysEffectState::NotApplied { .. }
    ));
    assert_eq!(waited.effective_reply, Some(ReplyChoice::Once));
    assert!(waited.was_downgraded);
    owner.dispose().await.unwrap();
}

/// SDV for the approval timeout taken from settings.
/// # Brief
/// Without a default timeout in the limits, the timeout comes from permissionWaitTimeoutMs in settings.
#[tokio::test]
async fn sdv_approval_timeout_from_settings() {
    use codeagent_plugin_permission::permission_evaluate::config::{
        PermissionSettings, ReadPermissionSettings,
    };
    struct TimeoutSettings;
    impl ReadPermissionSettings for TimeoutSettings {
        fn read_permission_settings(
            &self,
            _: Option<&std::path::Path>,
        ) -> codeagent_plugin_permission::contracts::permission::PermissionFuture<
            '_,
            PermissionSettings,
        > {
            Box::pin(async move {
                Ok(PermissionSettings {
                    permission_wait_timeout: Some(Duration::from_secs(5)),
                    ..PermissionSettings::default()
                })
            })
        }
    }
    let rt = runtime();
    support::session::mount(&rt.context()).await;
    let clock = Arc::new(TestClock::default());
    let owner = rt
        .context()
        .spawn(
            PreparedPlugin::prepare(
                PermissionApprovalPlugin,
                ApprovalConfig {
                    clock: clock.clone(),
                    settings_reader: Some(Arc::new(TimeoutSettings)),
                    register_builtin_effects: false,
                    ..ApprovalConfig::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let m = TestManager(rt.context().get::<PermissionApprovalService>().unwrap());
    let id = create(&m, "k").await;
    clock.advance(4_999);
    assert_eq!(state(&m, &id).await.state, AskState::Pending);
    clock.advance(1);
    assert_eq!(
        m.wait_permission_approval(id).await.unwrap().state,
        AskState::Expired
    );
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn pending_transition_owns_transfer_reply_expiry_and_cancel() {
    use core_runtime_services::recovery::{ApprovalBridge, ApprovalStatus, with_approval_bridge};
    let rt = runtime();
    let (owner, clock, m) = mount_with(&rt.context(), ApprovalLimits::default(), None, false).await;
    for action in [
        "transfer",
        "allow",
        "reject",
        "cancel",
        "expiry",
        "abort",
        "not-journaled",
    ] {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let output = recorded.clone();
        let bridge = ApprovalBridge::new(None, move |proof| {
            output.lock().unwrap().push(proof.clone());
            if proof.is_some() {
                if action == "not-journaled" {
                    ApprovalStatus::Invalid
                } else {
                    ApprovalStatus::Pending
                }
            } else if action == "transfer" {
                ApprovalStatus::Transferred
            } else {
                ApprovalStatus::Resolved
            }
        });
        let proof = json!({"session":"s", "workspace":"w", "subject":"alice", "id":action});
        assert!(bridge.bind_ask(
            proof.clone(),
            std::time::Instant::now() + Duration::from_secs(30)
        ));
        let mut pending = request(action);
        pending.correlation.category = "tool.execute".into();
        pending.timeout = Some(Duration::from_secs(2));
        let receipt = with_approval_bridge(Some(bridge.clone()), m.create_permission_ask(pending))
            .await
            .unwrap();
        let id = receipt.request.id;
        let original = recorded.lock().unwrap()[0].clone().unwrap();
        assert_eq!(original["tool"], proof);
        assert_eq!(original["approval_id"], id);
        assert_eq!(original["expires_ms"], receipt.request.deadline_at);
        assert!(!bridge.admitted());
        match action {
            "abort" => {
                assert!(bridge.disarm());
                let reply = m
                    .reply_permission_approval(reply(&id, "after-cancel", ReplyChoice::Once))
                    .await;
                assert!(matches!(
                    reply,
                    Err(ApprovalError::AlreadyFinalized(AskState::Cancelled))
                ));
                assert!(bridge.status() == ApprovalStatus::Resolved);
                assert!(!bridge.admitted());
            }
            "transfer" => {
                let reply = m
                    .reply_permission_approval(reply(&id, "late", ReplyChoice::Once))
                    .await;
                assert!(matches!(
                    reply,
                    Err(ApprovalError::AlreadyFinalized(AskState::Cancelled))
                ));
                assert!(bridge.status() == ApprovalStatus::Transferred);
                assert_eq!(
                    m.wait_permission_approval(id).await.unwrap().state,
                    AskState::Cancelled
                );
            }
            "expiry" => {
                clock.advance(2_001);
                assert_eq!(state(&m, &id).await.state, AskState::Expired);
            }
            "cancel" => {
                m.cancel_scope_permission_asks(receipt.request.scope)
                    .await
                    .unwrap();
                assert_eq!(state(&m, &id).await.state, AskState::Cancelled);
            }
            _ => {
                let choice = if action == "reject" {
                    ReplyChoice::Reject
                } else {
                    ReplyChoice::Once
                };
                let result = m
                    .reply_permission_approval(reply(&id, "ok", choice))
                    .await
                    .unwrap();
                assert!(result.applied);
                assert_eq!(
                    result.request.state,
                    if action == "reject" {
                        AskState::Rejected
                    } else {
                        AskState::Approved
                    }
                );
            }
        }
        assert_eq!(bridge.admitted(), action == "allow");
        assert_eq!(
            recorded.lock().unwrap().len(),
            if action == "not-journaled" { 1 } else { 2 }
        );
    }
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn restored_pending_requires_matching_live_context_and_new_atomic_receipt() {
    use core_runtime_services::recovery::{ApprovalBridge, ApprovalStatus, with_approval_bridge};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};
    let rt = runtime();
    let (owner, _, m) = mount_with(&rt.context(), ApprovalLimits::default(), None, false).await;
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    for action in ["mismatch", "expired", "store_error", "approved"] {
        let proof = json!({"session":"s", "workspace":"w", "subject":"alice", "id":action});
        let saved = json!({"tool":proof, "approval_id":"previous", "expires_ms": if action == "expired" { wall - 1 } else { wall + 5000 }});
        let bridge = ApprovalBridge::new(Some(saved), move |proof| match proof {
            Some(_) if action == "store_error" => ApprovalStatus::Invalid,
            Some(_) => ApprovalStatus::Pending,
            None => ApprovalStatus::Resolved,
        });
        if action == "mismatch" {
            assert!(!bridge.bind_ask(
                json!({"id":"altered"}),
                Instant::now() + Duration::from_secs(60)
            ));
            assert!(bridge.status() == ApprovalStatus::Invalid);
            continue;
        }
        assert!(bridge.bind_ask(proof, Instant::now() + Duration::from_secs(60)));
        let mut ask = request(action);
        ask.correlation.category = "tool.execute".into();
        let result = with_approval_bridge(Some(bridge.clone()), m.create_permission_ask(ask)).await;
        assert!(!bridge.admitted());
        if action == "approved" {
            let receipt = result.unwrap();
            assert!(receipt.created && receipt.request.id != "previous");
            assert!(receipt.request.deadline_at - receipt.request.created_at <= 5000);
            m.reply_permission_approval(reply(&receipt.request.id, "fresh", ReplyChoice::Once))
                .await
                .unwrap();
            assert!(bridge.admitted());
        } else {
            assert!(result.is_err());
        }
        assert_eq!(
            m.count_pending_permission_asks("s".into()).await.unwrap(),
            0
        );
    }
    owner.dispose().await.unwrap();
}
