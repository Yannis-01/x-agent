pub mod support;
use codeagent_plugin_authorization_and_approval::{
    ApprovalLimits,
    permission_approval_effects::{RuleGrantEffect, SessionModeGrantEffect},
    permission_rules::{
        GetPermissionRuleMatcherWithDefaults, ManagePermissionRules, MemoryRuleStore,
    },
};
use cordis_plugin_sdk::{
    Context, FiberHandle, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
};
use permission_approval_contracts::services::{
    permission::{CordisGetPermissionRuleMatcher, SessionPermissionModeService},
    permission_approval::provide_effect,
    permission_rules::RuleManagementService,
};
use permission_approval_contracts::{
    permission::{DecisionVote, ManageSessionPermissionMode},
    permission_approval::*,
    permission_rules::*,
};
use serde_json::json;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use support::{
    permission_approval::*,
    permission_evaluate::{mount_mode, mount_permission, open, runtime},
};
use tokio::sync::Semaphore;

pub struct Probe {
    pub schema: &'static str,
    pub result: EffectApplyOutcome,
    pub calls: AtomicUsize,
    pub entered: Semaphore,
    pub release: Option<Semaphore>,
    pub plans: Mutex<Vec<AlwaysAuthorizationPlan>>,
}
impl Probe {
    pub fn new(schema: &'static str, result: EffectApplyOutcome, gated: bool) -> Arc<Self> {
        Arc::new(Self {
            schema,
            result,
            calls: AtomicUsize::new(0),
            entered: Semaphore::new(0),
            release: gated.then(|| Semaphore::new(0)),
            plans: Mutex::new(Vec::new()),
        })
    }
    pub fn finish(&self) {
        self.release.as_ref().unwrap().add_permits(1);
    }
}
impl ApprovalEffectHandler for Probe {
    fn descriptor(&self) -> ApprovalEffectDescriptor {
        ApprovalEffectDescriptor {
            handler_id: "probe".into(),
            plan_schema: self.schema.into(),
        }
    }
    fn validate<'a>(
        &'a self,
        p: &'a AlwaysAuthorizationPlan,
        _: &'a CreateAskRequest,
    ) -> ApprovalFuture<'a, ValidatedEffectPlan> {
        Box::pin(async move {
            if p.plan_schema != self.schema {
                return Err(ApprovalError::InvalidRequest("schema".into()));
            }
            Ok(p.clone())
        })
    }
    fn apply<'a>(
        &'a self,
        _: String,
        p: &'a ValidatedEffectPlan,
        signal: EffectSignal,
    ) -> ApprovalFuture<'a, EffectApplyOutcome> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.plans.lock().unwrap().push(p.clone());
            self.entered.add_permits(1);
            if let Some(gate) = &self.release {
                gate.acquire().await.unwrap().forget();
            }
            if signal.is_cancelled() {
                return Ok(EffectApplyOutcome::NotApplied(
                    "cancelled before commit".into(),
                ));
            }
            Ok(self.result.clone())
        })
    }
}
async fn provider(root: &Context, probe: Arc<Probe>) -> FiberHandle {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new("effect", move |ctx: PluginRunContext, _: Arc<()>| {
                let probe = probe.clone();
                async move { provide_effect(&ctx, probe) }
            }),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap()
}
fn always(key: &str) -> CreateAskRequest {
    let mut r = request(key);
    r.always_plan = Some(AlwaysAuthorizationPlan {
        handler_id: "probe".into(),
        plan_schema: "v1".into(),
        parameters: json!({"scope":"unchanged"}),
        authorization_summary: "Only the displayed scope".into(),
    });
    r
}
async fn setup(
    root: &Context,
    probe: Arc<Probe>,
    limits: ApprovalLimits,
) -> (FiberHandle, FiberHandle, TestManager, Arc<TestClock>) {
    let e = provider(root, probe).await;
    let clock = Arc::new(TestClock::default());
    let (a, m) = mount(root, clock.clone(), limits).await;
    (a, e, m, clock)
}

/// SDV for unsupported Always.
/// # Brief
/// An unoffered choice leaves the request Pending.
#[tokio::test]
async fn sdv_ask_always_unoffered() {
    let runtime = runtime();
    let (a, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let id = m
        .create_permission_ask(access(), request("k"))
        .await
        .unwrap()
        .request
        .id;
    assert!(matches!(
        m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Always))
            .await,
        Err(ApprovalError::InvalidChoice)
    ));
    assert_eq!(
        m.get_permission_ask(access(), id).await.unwrap().state,
        AskState::Pending
    );
    a.dispose().await.unwrap();
}

/// SDV for a confirmed long-term authorization.
/// # Brief
/// Completion updates the effect once; reply replay returns the newest view.
#[tokio::test]
async fn sdv_ask_always_applied() {
    let runtime = runtime();
    let root = runtime.context();
    let probe = Probe::new(
        "v1",
        EffectApplyOutcome::Applied(json!({"saved":true})),
        false,
    );
    let (a, e, m, _) = setup(&root, probe.clone(), ApprovalLimits::default()).await;
    let id = m
        .create_permission_ask(access(), always("k"))
        .await
        .unwrap()
        .request
        .id;
    let cmd = reply(&id, "r", ReplyChoice::Always);
    let first = m
        .reply_permission_approval(access(), cmd.clone())
        .await
        .unwrap();
    let done = m
        .wait_permission_approval(access(), id.clone())
        .await
        .unwrap();
    assert_eq!(done.state, AskState::Approved);
    assert_eq!(done.effective_reply, Some(ReplyChoice::Always));
    assert!(!done.was_downgraded);
    let replay = m.reply_permission_approval(access(), cmd).await.unwrap();
    assert_eq!(replay.accepted_revision, first.accepted_revision);
    assert!(replay.request.revision > first.accepted_revision);
    assert!(matches!(
        replay.request.effect_state,
        AlwaysEffectState::Applied { .. }
    ));
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    a.dispose().await.unwrap();
    e.dispose().await.unwrap();
}

/// SDV for known absent long-term effects.
/// # Brief
/// Both explicit NotApplied and a missing current handler downgrade to Once.
#[tokio::test]
async fn sdv_ask_always_downgrade() {
    for unavailable in [false, true] {
        let runtime = runtime();
        let root = runtime.context();
        let probe = Probe::new(
            "v1",
            EffectApplyOutcome::NotApplied("business conflict".into()),
            false,
        );
        let (a, e, m, _) = setup(&root, probe.clone(), ApprovalLimits::default()).await;
        let id = m
            .create_permission_ask(access(), always("k"))
            .await
            .unwrap()
            .request
            .id;
        if unavailable {
            e.dispose().await.unwrap();
        }
        m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Always))
            .await
            .unwrap();
        let done = m.wait_permission_approval(access(), id).await.unwrap();
        assert_eq!(done.state, AskState::Approved);
        assert_eq!(done.effective_reply, Some(ReplyChoice::Once));
        assert!(done.was_downgraded);
        assert!(matches!(
            done.effect_state,
            AlwaysEffectState::NotApplied { .. }
        ));
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            usize::from(!unavailable)
        );
        a.dispose().await.unwrap();
        if !unavailable {
            e.dispose().await.unwrap();
        }
    }
}

/// SDV for unknown commit outcomes.
/// # Brief
/// The waiter cannot finish while local work remains active.
#[tokio::test]
async fn sdv_ask_always_unknown() {
    let runtime = runtime();
    let root = runtime.context();
    let probe = Probe::new(
        "v1",
        EffectApplyOutcome::OutcomeUnknown("lost receipt".into()),
        true,
    );
    let (a, e, m, _) = setup(&root, probe.clone(), ApprovalLimits::default()).await;
    let id = m
        .create_permission_ask(access(), always("k"))
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Always))
        .await
        .unwrap();
    probe.entered.acquire().await.unwrap().forget();
    let mut wait = Box::pin(m.wait_permission_approval(access(), id));
    pending(wait.as_mut()).await;
    probe.finish();
    let done = wait.await.unwrap();
    assert!(matches!(
        done.effect_state,
        AlwaysEffectState::OutcomeUnknown { .. }
    ));
    assert_eq!(done.effective_reply, None);
    assert!(!done.was_downgraded);
    a.dispose().await.unwrap();
    e.dispose().await.unwrap();
}

/// SDV for accepted work surviving the reply caller.
/// # Brief
/// The caller discards its accepted receipt and retries during the same effect.
#[tokio::test]
async fn sdv_ask_always_reply_disconnect() {
    let runtime = runtime();
    let root = runtime.context();
    let probe = Probe::new("v1", EffectApplyOutcome::Applied(json!(true)), true);
    let (a, e, m, _) = setup(&root, probe.clone(), ApprovalLimits::default()).await;
    let id = m
        .create_permission_ask(access(), always("k"))
        .await
        .unwrap()
        .request
        .id;
    let command = reply(&id, "r", ReplyChoice::Always);
    drop(
        m.reply_permission_approval(access(), command.clone())
            .await
            .unwrap(),
    );
    probe.entered.acquire().await.unwrap().forget();
    let retry = m
        .reply_permission_approval(access(), command)
        .await
        .unwrap();
    assert!(retry.replayed);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    probe.finish();
    assert_eq!(
        m.wait_permission_approval(access(), id)
            .await
            .unwrap()
            .effective_reply,
        Some(ReplyChoice::Always)
    );
    a.dispose().await.unwrap();
    e.dispose().await.unwrap();
}

/// SDV for waiting for actual Always completion.
/// # Brief
/// A terminal single-call approval with a pending effect is not a complete result.
#[tokio::test]
async fn sdv_ask_wait_effect() {
    let runtime = runtime();
    let root = runtime.context();
    let probe = Probe::new("v1", EffectApplyOutcome::Applied(json!(true)), true);
    let (a, e, m, _) = setup(&root, probe.clone(), ApprovalLimits::default()).await;
    let id = m
        .create_permission_ask(access(), always("k"))
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(access(), reply(&id, "r", ReplyChoice::Always))
        .await
        .unwrap();
    probe.entered.acquire().await.unwrap().forget();
    let mut wait = Box::pin(m.wait_permission_approval(access(), id));
    pending(wait.as_mut()).await;
    probe.finish();
    assert_eq!(
        wait.await.unwrap().effective_reply,
        Some(ReplyChoice::Always)
    );
    a.dispose().await.unwrap();
    e.dispose().await.unwrap();
}

/// SDV for frozen plan schema compatibility.
/// # Brief
/// Compatible current handlers preserve parameters; incompatible ones cannot reinterpret them.
#[tokio::test]
async fn sdv_ask_plan_compatibility() {
    let runtime = runtime();
    let root = runtime.context();
    let p = Probe::new("v1", EffectApplyOutcome::Applied(json!(true)), false);
    let (a, e, m, _) = setup(&root, p, ApprovalLimits::default()).await;
    let r = always("a");
    let first = m
        .create_permission_ask(access(), r.clone())
        .await
        .unwrap()
        .request
        .id;
    let second = m
        .create_permission_ask(access(), always("b"))
        .await
        .unwrap()
        .request
        .id;
    e.dispose().await.unwrap();
    let v2 = provider(
        &root,
        Probe::new("v2", EffectApplyOutcome::Applied(json!(true)), false),
    )
    .await;
    m.reply_permission_approval(access(), reply(&first, "r", ReplyChoice::Always))
        .await
        .unwrap();
    assert!(
        m.wait_permission_approval(access(), first)
            .await
            .unwrap()
            .was_downgraded
    );
    v2.dispose().await.unwrap();
    let check_permission_approval_plan =
        Probe::new("v1", EffectApplyOutcome::Applied(json!(true)), false);
    let v1 = provider(&root, check_permission_approval_plan.clone()).await;
    m.reply_permission_approval(access(), reply(&second, "r", ReplyChoice::Always))
        .await
        .unwrap();
    m.wait_permission_approval(access(), second).await.unwrap();
    {
        let plans = check_permission_approval_plan.plans.lock().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans.first(), r.always_plan.as_ref());
    }
    a.dispose().await.unwrap();
    v1.dispose().await.unwrap();
}

/// SDV for extending authorization handlers.
/// # Brief
/// A new Cordis contribution changes new requests without changing the state machine.
#[tokio::test]
async fn sdv_ask_effect_extension() {
    let runtime = runtime();
    let root = runtime.context();
    let (a, m) = mount(
        &root,
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let before = m
        .create_permission_ask(access(), always("before"))
        .await
        .unwrap();
    assert!(
        !before
            .request
            .allowed_replies
            .contains(&ReplyChoice::Always)
    );
    let e = provider(
        &root,
        Probe::new("v1", EffectApplyOutcome::Applied(json!(true)), false),
    )
    .await;
    let after = m
        .create_permission_ask(access(), always("after"))
        .await
        .unwrap();
    assert!(after.request.allowed_replies.contains(&ReplyChoice::Always));
    let replay = m
        .create_permission_ask(access(), always("before"))
        .await
        .unwrap();
    assert_eq!(replay.request.id, before.request.id);
    assert!(
        !replay
            .request
            .allowed_replies
            .contains(&ReplyChoice::Always)
    );
    a.dispose().await.unwrap();
    e.dispose().await.unwrap();
}

/// SDV for queued versus running effect deadlines.
/// # Brief
/// A queued expired job never executes; running local work must really end first.
#[tokio::test]
async fn sdv_ask_effect_deadline() {
    let runtime = runtime();
    let root = runtime.context();
    let probe = Probe::new("v1", EffectApplyOutcome::Applied(json!(true)), true);
    let limits = ApprovalLimits {
        effect_concurrency: 1,
        ..ApprovalLimits::default()
    };
    let (a, e, m, clock) = setup(&root, probe.clone(), limits).await;
    let mut first_request = always("first");
    first_request.timeout = Some(std::time::Duration::from_secs(30));
    let mut second_request = always("second");
    second_request.timeout = Some(std::time::Duration::from_secs(30));
    let first = m
        .create_permission_ask(access(), first_request)
        .await
        .unwrap()
        .request
        .id;
    let second = m
        .create_permission_ask(access(), second_request)
        .await
        .unwrap()
        .request
        .id;
    m.reply_permission_approval(access(), reply(&first, "r", ReplyChoice::Always))
        .await
        .unwrap();
    probe.entered.acquire().await.unwrap().forget();
    m.reply_permission_approval(access(), reply(&second, "r", ReplyChoice::Always))
        .await
        .unwrap();
    clock.advance(30000);
    let queued = m.get_permission_ask(access(), second).await.unwrap();
    assert!(matches!(
        queued.effect_state,
        AlwaysEffectState::NotApplied { .. }
    ));
    let running = m.get_permission_ask(access(), first.clone()).await.unwrap();
    assert_eq!(running.effect_state, AlwaysEffectState::Pending);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    probe.finish();
    let done = m.wait_permission_approval(access(), first).await.unwrap();
    assert!(matches!(
        done.effect_state,
        AlwaysEffectState::NotApplied { .. }
    ));
    a.dispose().await.unwrap();
    e.dispose().await.unwrap();
}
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

/// SDV for idempotent business rule grants.
/// # Brief
/// Retrying an old effect cannot restore a rule deleted by the user.
#[tokio::test]
async fn sdv_rule_grant_idempotent() {
    use permission_approval_contracts::services::permission::extensions::provide_policy;
    let runtime = runtime();
    let root = runtime.context();
    let matchers = Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
        CordisGetPermissionRuleMatcher(root.clone()),
    )));
    let repo = Arc::new(ManagePermissionRules::new(
        Arc::new(MemoryRuleStore::default()),
        matchers,
    ));
    let backend = repo.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("rule-service", move |ctx: PluginRunContext, _: Arc<()>| {
                    let backend = backend.clone();
                    async move {
                        ctx.provide(Arc::new(RuleManagementService::new(backend.clone())))
                            .map_err(std::io::Error::other)?;
                        provide_policy(
                            &ctx,
                            Arc::new(
                                codeagent_plugin_authorization_and_approval::permission_rules::EvaluatePermissionRules::new(
                                    backend,
                                ),
                            ),
                        )
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let handler = RuleGrantEffect::new(root.get::<RuleManagementService>().unwrap());
    let plan = AlwaysAuthorizationPlan {
        handler_id: "rule_grant".into(),
        plan_schema: "rule-grant/v1".into(),
        parameters: json!({"scope":support::permission_evaluate::scope(),"expected_revision":0,"rules":[{"id":"grant","matcher_id":"tool_name_equals","behavior":"Allow","parameters":{"name":"read"}}]}),
        authorization_summary: "Allow read".into(),
    };
    let r = request("k");
    handler.validate(&plan, &r).await.unwrap();
    let first = handler
        .apply("effect".into(), &plan, signal())
        .await
        .unwrap();
    assert!(matches!(first, EffectApplyOutcome::Applied(_)));
    repo.update_permission_rules(
        support::permission_evaluate::scope(),
        1,
        vec![RuleChange::Remove("grant".into())],
    )
    .await
    .unwrap();
    assert_eq!(
        handler
            .apply("effect".into(), &plan, signal())
            .await
            .unwrap(),
        first
    );
    assert!(
        repo.get_permission_rules(support::permission_evaluate::scope())
            .await
            .unwrap()
            .rules
            .is_empty()
    );
    let mut changed = plan;
    changed.parameters["rules"][0]["parameters"]["name"] = json!("write");
    assert!(matches!(
        handler
            .apply("effect".into(), &changed, signal())
            .await
            .unwrap(),
        EffectApplyOutcome::NotApplied(_)
    ));
    owner.dispose().await.unwrap();
}

/// SDV for versioned mode-grant conflicts.
/// # Brief
/// An intervening user selection must not be overwritten by an old approval.
#[tokio::test]
async fn sdv_mode_grant_conflict() {
    let runtime = runtime();
    let root = runtime.context();
    let a = mount_mode(&root, "a", "v1", DecisionVote::Ask).await;
    let b = mount_mode(&root, "b", "v1", DecisionVote::Allow).await;
    let permission = mount_permission(&root, vec![]).await;
    open(&root, "a").await;
    let reference = root.get::<SessionPermissionModeService>().unwrap();
    let handler = SessionModeGrantEffect::new(reference.clone());
    let plan = AlwaysAuthorizationPlan {
        handler_id: "session_mode_grant".into(),
        plan_schema: "session-mode-grant/v1".into(),
        parameters: json!({"scope":support::permission_evaluate::scope(),"expected_revision":0,"mode_id":"b"}),
        authorization_summary: "Select b".into(),
    };
    handler.validate(&plan, &request("k")).await.unwrap();
    let accepted = handler
        .apply("accepted".into(), &plan, signal())
        .await
        .unwrap();
    assert!(matches!(accepted, EffectApplyOutcome::Applied(_)));
    reference
        .call_async(|s, _| async move {
            s.set_session_permission_mode(support::permission_evaluate::scope(), Some("a".into()))
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        handler
            .apply("accepted".into(), &plan, signal())
            .await
            .unwrap(),
        accepted
    );
    assert!(matches!(
        handler
            .apply("effect".into(), &plan, signal())
            .await
            .unwrap(),
        EffectApplyOutcome::NotApplied(_)
    ));
    let current = reference
        .call_async(|s, _| async move {
            s.get_session_permission_mode(support::permission_evaluate::scope())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.binding.mode_id, "a");
    permission.dispose().await.unwrap();
    b.dispose().await.unwrap();
    a.dispose().await.unwrap();
}
