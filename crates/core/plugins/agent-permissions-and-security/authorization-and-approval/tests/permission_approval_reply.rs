//! 审批部分的行为测试：超时、连续超时提示、级联拒绝和“始终允许”的三种效果。
pub mod support;
use codeagent_plugin_authorization_and_approval::{
    ApprovalConfig, ApprovalLimits, PermissionApprovalPlugin,
    permission_approval_effects::{PermissionSettingsWriter, SettingsRuleGrantEffect},
};
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin, sdk::FunctionPlugin};
use permission_approval_contracts::permission_approval::*;
use permission_approval_contracts::services::permission_approval::PermissionApprovalService;
use serde_json::json;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::permission_approval::{TestClock, TestManager, access, reply, request};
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
async fn mount_with(
    root: &Context,
    limits: ApprovalLimits,
    writer: Option<Arc<dyn PermissionSettingsWriter>>,
    builtin_effects: bool,
) -> (FiberHandle, Arc<TestClock>, TestManager) {
    let clock = Arc::new(TestClock::default());
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                PermissionApprovalPlugin,
                ApprovalConfig {
                    clock: clock.clone(),
                    limits,
                    settings_writer: writer,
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
    m.create_permission_ask(access(), request(key))
        .await
        .unwrap()
        .request
        .id
}

async fn state(m: &TestManager, id: &str) -> AskRequestView {
    m.get_permission_ask(access(), id.to_owned()).await.unwrap()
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
    let zero = m
        .create_permission_ask(access(), zero)
        .await
        .unwrap()
        .request
        .id;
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
    let waited = m
        .wait_permission_approval(access(), id.clone())
        .await
        .unwrap();
    assert_eq!(waited.state, AskState::Expired);
    assert!(matches!(
        m.reply_permission_approval(access(), reply(&id, "late", ReplyChoice::Once))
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
        let waited = m.wait_permission_approval(access(), id).await.unwrap();
        assert_eq!(waited.state, AskState::Expired);
        assert_eq!(waited.notes.len(), usize::from(streak == 5), "{streak}");
    }
    // 用户正常回复后连续计数清零。
    let answered = create(&m, "answered").await;
    m.reply_permission_approval(access(), reply(&answered, "r", ReplyChoice::Once))
        .await
        .unwrap();
    let id = create(&m, "after").await;
    clock.advance(5_000);
    let waited = m.wait_permission_approval(access(), id).await.unwrap();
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
    m.reply_permission_approval(access(), reply(&second, "r", ReplyChoice::Reject))
        .await
        .unwrap();
    assert_eq!(state(&m, &second).await.state, AskState::Rejected);
    for id in [&first, &third] {
        let view = m
            .wait_permission_approval(access(), id.clone())
            .await
            .unwrap();
        assert_eq!(view.state, AskState::Cancelled);
        assert_eq!(view.cancelled_by.as_deref(), Some(second.as_str()));
    }
    // 对已经结束的请求再次拒绝不会改变它的状态。
    assert!(matches!(
        m.reply_permission_approval(access(), reply(&first, "again", ReplyChoice::Reject))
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
    m.reply_permission_approval(access(), reply(&first, "r", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(state(&m, &first).await.state, AskState::Approved);
    assert_eq!(state(&m, &second).await.state, AskState::Pending);
    assert_eq!(state(&m, &second).await.cancelled_by, None);
    owner.dispose().await.unwrap();
}

#[derive(Default)]
struct RecordingWriter {
    calls: Mutex<Vec<(String, Option<String>, usize)>>,
    fail: Option<&'static str>,
}
impl PermissionSettingsWriter for RecordingWriter {
    fn write_permission_rules<'a>(
        &'a self,
        source: &'a str,
        directory: Option<&'a str>,
        rules: Vec<permission_approval_contracts::permission_rules::RuleSpec>,
    ) -> ApprovalFuture<'a, ()> {
        Box::pin(async move {
            if let Some(reason) = self.fail {
                let _ = reason;
                return Err(ApprovalError::InvalidRequest("config write refused".into()));
            }
            self.calls
                .lock()
                .map_err(|_| ApprovalError::StoreFailure("poisoned".into()))?
                .push((source.to_owned(), directory.map(str::to_owned), rules.len()));
            Ok(())
        })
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
/// The effect writes the frozen rules through the settings writer; without a writer it is not applied.
#[tokio::test]
async fn sdv_approval_always_effects() {
    let writer = Arc::new(RecordingWriter::default());
    let handler =
        SettingsRuleGrantEffect::new(Some(writer.clone() as Arc<dyn PermissionSettingsWriter>));
    let r = request("k");
    let plan = settings_plan();
    handler.validate(&plan, &r).await.unwrap();
    let outcome = handler
        .apply("effect".into(), &plan, signal())
        .await
        .unwrap();
    assert!(matches!(outcome, EffectApplyOutcome::Applied(_)));
    assert_eq!(
        writer.calls.lock().unwrap().as_slice(),
        [(
            "localSettings".to_owned(),
            Some("/work/project".to_owned()),
            1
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
    let failing = SettingsRuleGrantEffect::new(Some(Arc::new(RecordingWriter {
        fail: Some("refused"),
        ..RecordingWriter::default()
    }) as Arc<dyn PermissionSettingsWriter>));
    assert!(matches!(
        failing
            .apply("effect".into(), &plan, signal())
            .await
            .unwrap(),
        EffectApplyOutcome::NotApplied(_)
    ));
}

/// SDV for an Always grant that later satisfies the rule check.
/// # Brief
/// A rule granted through the built-in rule effect makes the next evaluation of the same tool allow.
#[tokio::test]
async fn sdv_approval_always_rule_applies() {
    let rt = runtime();
    let root = rt.context();
    let permission = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "default").await;
    let (owner, _, m) = mount_with(&rt.context(), ApprovalLimits::default(), None, false).await;
    let handler = Arc::new(codeagent_plugin_authorization_and_approval::permission_approval_effects::RuleGrantEffect::new(
        root.get::<permission_approval_contracts::services::permission_rules::RuleManagementService>().unwrap(),
    ));
    let rules =
        root
            .spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new(
                        "rule-grant",
                        move |ctx: cordis_plugin_sdk::PluginRunContext, _: Arc<()>| {
                            let handler = handler.clone();
                            async move {
                                permission_approval_contracts::services::permission_approval::provide_effect(&ctx, handler)
                            }
                        },
                    ),
                    (),
                )
                .unwrap(),
            )
            .await
            .unwrap();
    let plan = AlwaysAuthorizationPlan {
        handler_id: "rule_grant".into(),
        plan_schema: "rule-grant/v1".into(),
        parameters: json!({"scope":support::permission_evaluate::scope(),"expected_revision":0,"rules":[{"id":"granted","matcher_id":"tool_name_equals","behavior":"Allow","parameters":{"name":"granted-tool"}}]}),
        authorization_summary: "Always allow granted-tool".into(),
    };
    let mut r = request("k");
    r.always_plan = Some(plan);
    let id = m
        .create_permission_ask(access(), r)
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(access(), reply(&id, "always", ReplyChoice::Always))
        .await
        .unwrap();
    let waited = m.wait_permission_approval(access(), id).await.unwrap();
    assert_eq!(waited.state, AskState::Approved);
    assert!(matches!(
        waited.effect_state,
        AlwaysEffectState::Applied { .. }
    ));
    let config = codeagent_plugin_authorization_and_approval::PermissionConfig::default();
    let before = support::permission_evaluate::evaluate_request(
        &root,
        config.clone(),
        support::permission_evaluate::request("other-tool", json!({})),
    )
    .await
    .unwrap();
    assert!(matches!(
        before,
        permission_approval_contracts::permission::PermissionDecision::Ask(_)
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
        permission_approval_contracts::permission::PermissionDecision::Allow { .. }
    ));
    rules.dispose().await.unwrap();
    owner.dispose().await.unwrap();
    permission.dispose().await.unwrap();
}

/// SDV for a failed long-term effect.
/// # Brief
/// When the settings write fails the approval still holds and reports that the long-term grant was not applied.
#[tokio::test]
async fn sdv_approval_effect_failure() {
    let rt = runtime();
    let writer = Arc::new(RecordingWriter {
        fail: Some("refused"),
        ..RecordingWriter::default()
    });
    let (owner, _, m) = mount_with(
        &rt.context(),
        ApprovalLimits::default(),
        Some(writer as Arc<dyn PermissionSettingsWriter>),
        true,
    )
    .await;
    let mut r = request("k");
    r.always_plan = Some(settings_plan());
    let id = m
        .create_permission_ask(access(), r)
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(access(), reply(&id, "always", ReplyChoice::Always))
        .await
        .unwrap();
    let waited = m.wait_permission_approval(access(), id).await.unwrap();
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
    use codeagent_plugin_authorization_and_approval::permission_evaluate::config::{
        PermissionSettings, ReadPermissionSettings,
    };
    struct TimeoutSettings;
    impl ReadPermissionSettings for TimeoutSettings {
        fn read_permission_settings(
            &self,
            _: Option<&std::path::Path>,
        ) -> permission_approval_contracts::permission::PermissionFuture<'_, PermissionSettings>
        {
            Box::pin(async move {
                Ok(PermissionSettings {
                    permission_wait_timeout: Some(Duration::from_secs(5)),
                    ..PermissionSettings::default()
                })
            })
        }
    }
    let rt = runtime();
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
        m.wait_permission_approval(access(), id)
            .await
            .unwrap()
            .state,
        AskState::Expired
    );
    owner.dispose().await.unwrap();
}
