//! 验证三类可信驱动复用同一审批、意图和证明门槛。

use super::*;
use codeagent_plugin_agent_runtime_v2::v1::effects::artifact::hash;
use codeagent_plugin_session_management::storage::{
    ApprovalDecisionRecord, ApprovalOverview, MessageTurnAdmission, NewApprovalRequest,
    SqliteStore, TurnVersion, TurnWrite,
};
use core_contracts::ApprovalId;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

#[path = "tests/ledger_generation.rs"]
mod ledger_generation;

struct Driver<const ROLE: u8>(Cell<bool>);

impl<const ROLE: u8> Driver<ROLE> {
    const KIND: ExternalInvocationKind = match ROLE {
        0 => ExternalInvocationKind::Provider,
        1 => ExternalInvocationKind::Tool,
        _ => ExternalInvocationKind::Executor,
    };
    const PLUGIN_ID: &'static str = "fixture.effect";
    const PLUGIN_VERSION: &'static str = "1.0.0";
    const CAPABILITY: &'static str = match ROLE {
        0 => "provider.write",
        1 => "tool.write",
        _ => "executor.write",
    };
    const ACTION: &'static str = "record";
    const REQUIRED_PERMISSIONS: &'static [&'static str] = &["record:write"];
    const POLICY_VERSION: &'static str = "fixture.v1";
}

impl<const ROLE: u8> EffectEvidence for Driver<ROLE> {
    fn descriptor(&self) -> EffectDescriptor<'_> {
        EffectDescriptor {
            kind: Self::KIND,
            plugin_id: Self::PLUGIN_ID,
            plugin_version: Self::PLUGIN_VERSION,
            capability: Self::CAPABILITY,
            action: Self::ACTION,
            required_permissions: Self::REQUIRED_PERMISSIONS,
            policy_version: Self::POLICY_VERSION,
            package_digest: None,
        }
    }
    fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>> {
        Ok(self.0.get().then(|| {
            ConfirmedReference::new(format!(
                "proof:{}:{}",
                key.invocation_id, key.request_digest
            ))
            .unwrap()
        }))
    }
}

#[test]
fn approved_effect_drivers_admit_once_and_replay_only_confirmed_receipts() {
    verified_replay::<0>();
    verified_replay::<1>();
    verified_replay::<2>();
}

#[test]
fn trusted_capability_denial_stops_an_already_approved_effect_before_admission() {
    let (state, context, approval) = prepare::<1>();
    state.lock_policy().unwrap().restrict_capability(
        Driver::<1>::CAPABILITY,
        codeagent_plugin_authorization_and_approval::gateway::CapabilityRestriction::Deny,
    );
    let denied = dispatch(
        &state,
        attempt::<1>(&context, &approval),
        &Driver::<1>(Cell::new(false)),
        |_| panic!("此能力当前已明确拒绝，不能发布已有审批的副作用"),
    );
    assert!(matches!(denied, Ok(DispatchOutcome::Denied)));
    assert!(
        !state
            .storage
            .unwrap()
            .pending_external_invocation("t", 4)
            .unwrap()
    );
}

#[test]
fn successful_publication_without_verified_evidence_remains_unconfirmed() {
    let (state, context, approval) = prepare::<1>();
    let driver = Driver::<1>(Cell::new(false));
    let make = || attempt::<1>(&context, &approval);
    for result in [
        dispatch(&state, make(), &driver, |_| Ok(())),
        dispatch(&state, make(), &driver, |_| {
            panic!("ambiguous intent re-dispatched")
        }),
    ] {
        assert!(matches!(result, Err(ErrorCategory::SideEffectUnknown)));
    }
    assert!(
        state
            .storage
            .unwrap()
            .pending_external_invocation("t", 4)
            .unwrap()
    );
}

#[test]
fn approved_descriptor_cannot_be_dispatched_by_another_kind_of_driver() {
    let (state, context, approval) = prepare::<1>();
    let driver = Driver::<2>(Cell::new(true));
    let outcome = dispatch(&state, attempt::<1>(&context, &approval), &driver, |_| {
        panic!("approved tool was sent to executor")
    })
    .unwrap();
    assert!(matches!(outcome, DispatchOutcome::Denied));
    assert!(
        !state
            .storage
            .unwrap()
            .pending_external_invocation("t", 4)
            .unwrap()
    );
}

#[test]
fn replacing_the_deployment_pin_invalidates_the_approval_descriptor() {
    let (state, context, approval) = prepare::<2>();
    let mut attempt = attempt::<2>(&context, &approval);
    attempt.capability.policy_version = "fixture.v1:another-package".into();
    let result = dispatch(&state, attempt, &Driver::<2>(Cell::new(false)), |_| {
        panic!("an approval for another package was dispatched")
    });
    assert!(matches!(result, Ok(DispatchOutcome::Denied)));
}

struct PinnedExecutor<'a> {
    package: &'a str,
    policy: &'a str,
    published: Cell<bool>,
}

impl EffectEvidence for PinnedExecutor<'_> {
    fn descriptor(&self) -> EffectDescriptor<'_> {
        EffectDescriptor {
            kind: ExternalInvocationKind::Executor,
            plugin_id: "fixture.executor",
            plugin_version: "1.0.0",
            capability: "executor.save_note",
            action: "save_note",
            required_permissions: &["artifact:write"],
            policy_version: self.policy,
            package_digest: Some(self.package),
        }
    }

    fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>> {
        Ok(self.published.get().then(|| {
            ConfirmedReference::new(format!(
                "artifact:{}:{}",
                key.invocation_id, key.request_digest
            ))
            .unwrap()
        }))
    }
}

#[test]
fn changing_only_the_exact_executor_package_cannot_use_the_previous_approval() {
    let original = hash(b"approved package");
    let replacement = hash(b"another package with the same plugin id and version");
    let driver = |package: &str| format!("fixture.executor.v1:{package}");
    let policy = driver(&original);
    let another_policy = driver(&replacement);
    let original = PinnedExecutor {
        package: &original,
        policy: &policy,
        published: Cell::new(false),
    };
    let replacement = PinnedExecutor {
        package: &replacement,
        policy: &another_policy,
        published: Cell::new(false),
    };
    let request = |descriptor: EffectDescriptor<'_>| ApprovalCapability {
        plugin_id: descriptor.plugin_id.into(),
        plugin_version: descriptor.plugin_version.into(),
        capability: descriptor.capability.into(),
        action: descriptor.action.into(),
        parameter_digest: hash(b"approved note"),
        permissions: ["artifact:write".to_owned()].into(),
        risk: ApprovalRisk::Critical,
        policy_version: descriptor.policy_version.into(),
    };
    let (state, context, approval) = prepare_with_capability(request(original.descriptor()));
    let attempt = |driver: &PinnedExecutor<'_>| ApprovedEffect {
        capability: request(driver.descriptor()),
        context: &context,
        approval: &approval,
        turn_version: 4,
        budget: Budget::new(100, 32),
    };
    assert!(matches!(
        dispatch(&state, attempt(&replacement), &replacement, |_| {
            panic!("the replacement used another package's approval")
        }),
        Err(ErrorCategory::Conflict),
    ));
    let store = state.storage.as_ref().unwrap();
    assert!(!store.pending_external_invocation("t", 4).unwrap());
    assert!(matches!(
        dispatch(&state, attempt(&original), &original, |_| {
            assert!(store.pending_external_invocation("t", 4).unwrap());
            original.published.set(true);
            Ok(())
        }),
        Ok(DispatchOutcome::Confirmed(_)),
    ));
    assert!(!store.pending_external_invocation("t", 4).unwrap());
}

#[test]
fn only_provably_unpublished_outcomes_release_the_invocation_slot() {
    let (state, context, approval) = prepare::<1>();
    let driver = Driver::<1>(Cell::new(false));
    let outcome = dispatch(&state, attempt::<1>(&context, &approval), &driver, |_| {
        Err(PublicationFailure::NotPublished(ErrorCategory::Cancelled))
    });
    assert!(matches!(outcome, Err(ErrorCategory::Cancelled)));
    let store = state.storage.as_ref().unwrap();
    assert!(!store.pending_external_invocation("t", 4).unwrap());
    assert!(
        store
            .read_events("s", 0, 32)
            .unwrap()
            .iter()
            .any(|event| event.event_type == "InvocationNotPublished")
    );
    let replay = dispatch(&state, attempt::<1>(&context, &approval), &driver, |_| {
        panic!("a closed approval cannot re-dispatch")
    });
    assert!(matches!(replay, Err(ErrorCategory::Unavailable)));

    let (state, context, approval) = prepare::<1>();
    let outcome = dispatch(&state, attempt::<1>(&context, &approval), &driver, |_| {
        Err(PublicationFailure::Uncertain)
    });
    assert!(matches!(outcome, Err(ErrorCategory::SideEffectUnknown)));
    assert!(
        state
            .storage
            .unwrap()
            .pending_external_invocation("t", 4)
            .unwrap()
    );
}

fn verified_replay<const ROLE: u8>() {
    let (state, context, approval) = prepare::<ROLE>();
    let driver = Driver::<ROLE>(Cell::new(false));
    let store = state.storage.as_ref().unwrap();
    let make = || attempt::<ROLE>(&context, &approval);
    let first = dispatch(&state, make(), &driver, |_| {
        assert!(store.pending_external_invocation("t", 4).unwrap());
        driver.0.set(true);
        Ok(())
    })
    .unwrap();
    let replay = dispatch(&state, make(), &driver, |_| {
        panic!("confirmed effect re-dispatched")
    })
    .unwrap();
    let (DispatchOutcome::Confirmed(first), DispatchOutcome::Confirmed(replay)) = (first, replay)
    else {
        panic!("expected confirmed proof");
    };
    assert_eq!(first.as_str(), replay.as_str());
    assert!(!store.pending_external_invocation("t", 4).unwrap());
}

fn attempt<'a, const ROLE: u8>(
    context: &'a CallContext,
    approval: &'a ApprovalId,
) -> ApprovedEffect<'a> {
    ApprovedEffect {
        capability: capability::<ROLE>(),
        context,
        approval,
        turn_version: 4,
        budget: Budget::new(100, 32),
    }
}

fn capability<const ROLE: u8>() -> ApprovalCapability {
    ApprovalCapability {
        plugin_id: Driver::<ROLE>::PLUGIN_ID.into(),
        plugin_version: Driver::<ROLE>::PLUGIN_VERSION.into(),
        capability: Driver::<ROLE>::CAPABILITY.into(),
        action: Driver::<ROLE>::ACTION.into(),
        parameter_digest: hash(b"evidence input"),
        permissions: ["record:write".to_owned()].into(),
        risk: ApprovalRisk::Critical,
        policy_version: Driver::<ROLE>::POLICY_VERSION.into(),
    }
}

fn prepare<const ROLE: u8>() -> (ServerState, CallContext, ApprovalId) {
    prepare_with_capability(capability::<ROLE>())
}

fn prepare_with_capability(
    capability: ApprovalCapability,
) -> (ServerState, CallContext, ApprovalId) {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "owner", ".", "policy", now)
        .unwrap();
    store.create_session("s", "w", "config", now, now).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "config", "{}", now)
        .unwrap();
    store
        .admit_local_turn(
            MessageTurnAdmission {
                turn_id: "t",
                session_id: "s",
                branch_id: "b",
                input_message_id: "message",
                config_snapshot_id: "config",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: "queued",
                request_id: "request",
                idempotency_key: "submit",
                input_reference: "message",
                role: "user",
                content_json: Some("fixture"),
                content_digest: "digest",
                now,
            },
            TurnVersion {
                state: "Running",
                version: 2,
            },
            "[]",
            None,
        )
        .unwrap();
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(30),
        "owner".into(),
    );
    context.turn_id = Some("t".into());
    context.session_id = Some("s".into());
    context.workspace_id = Some("w".into());
    let approval = ApprovalId::from("approval-turn-0123456789abcdef0123456789abcdef");
    let request = capability_request(capability, &context).unwrap();
    let digest = crate::approval::binding_digest(&request);
    let binding = || crate::approval::binding(approval.as_str(), &request, &digest);
    let waiting = TurnVersion {
        state: "WaitingApproval",
        version: 3,
    };
    let change = TurnWrite {
        turn_id: "t",
        session_id: "s",
        before: TurnVersion {
            state: "Running",
            version: 2,
        },
        after: waiting,
    };
    store
        .commit_approval_checkpoint_with_request(
            change,
            1,
            "already verified",
            NewApprovalRequest {
                binding: binding(),
                plugin_id: &request.plugin_id,
                parameter_digest: &request.parameter_digest,
                risk: "critical",
                policy_version: &request.policy_version,
                expires_at: request.now + 120,
                overview: Some(ApprovalOverview {
                    plugin_version: &request.plugin_version,
                    capability: &request.capability,
                    action: &request.action,
                    permissions: &request.permissions,
                }),
            },
        )
        .unwrap();
    store
        .commit_http_approval(ApprovalDecisionRecord {
            binding: binding(),
            request_id: "approved",
            idempotency_key: "approved",
            decision_digest: "digest",
            decision: "approved",
            turn_state_version: 3,
            now: request.now,
        })
        .unwrap();
    let resume = TurnWrite {
        before: waiting,
        after: TurnVersion {
            state: "Running",
            version: 4,
        },
        ..change
    };
    store
        .consume_approved_checkpoint(
            resume,
            &store.load_approval_checkpoint("t", 3).unwrap().unwrap(),
            &binding(),
            request.now,
        )
        .unwrap();
    let state = ServerState::with_storage(store);
    state
        .capability_gateway
        .lock()
        .unwrap()
        .register_permissions(request.plugin_id, request.permissions);
    (state, context, approval)
}
