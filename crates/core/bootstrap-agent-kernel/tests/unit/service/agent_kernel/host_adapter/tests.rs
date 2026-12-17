//! host_adapter 单元测试：身份派生稳定性、登记冲突、绑定冻结与状态映射。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{AgentOptions, Prompt};
use core_contracts::agent_kernel::{DigestAlgorithm, RunTerminal};

fn request(session: &str, text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        SessionId::new(session),
        Prompt::text(text),
        AgentOptions::new(session.into(), "assistant"),
    )
}

fn label_digest(label: &str) -> Digest {
    Digest::new(
        DigestAlgorithm::Sha256,
        digest::sha256_hex(label.as_bytes()),
    )
    .expect("fixture digest is canonical")
}

fn facts() -> HostBindingFacts {
    HostBindingFacts {
        subject: SubjectRef {
            subject_kind: "user".to_owned(),
            subject_id: "subject-1".into(),
        },
        tool_catalog_digest: label_digest("catalog"),
        policy_generation: 1,
        policy_digest: label_digest("policy"),
        permission_boundary_digest: label_digest("boundary"),
        config_snapshot: serde_json::json!({"base": "config"}),
        default_limits: RunLimits {
            max_turns: Some(8),
            max_total_tokens: Some(100_000),
            total_time_ms: Some(60_000),
        },
    }
}

#[test]
fn identity_derivation_is_stable_and_separated() {
    let session = SessionId::new("session-a");
    let turn = turn_id_for(&session, "prompt-1").expect("turn id derives");
    let again = turn_id_for(&session, "prompt-1").expect("turn id derives again");
    assert_eq!(turn, again, "same input must derive the same turn id");
    assert!(turn.as_str().starts_with("turn-"));
    assert!(turn.as_str().len() <= 128);

    let other_prompt = turn_id_for(&session, "prompt-2").expect("other prompt derives");
    assert_ne!(turn, other_prompt);
    let other_session =
        turn_id_for(&SessionId::new("session-b"), "prompt-1").expect("other session derives");
    assert_ne!(turn, other_session);

    let operation = operation_id_for(&session, "prompt-1").expect("operation derives");
    assert_eq!(
        operation,
        operation_id_for(&session, "prompt-1").expect("operation derives again")
    );
    assert!(operation.as_str().starts_with("op-"));
    assert_ne!(
        operation,
        operation_id_for(&session, "prompt-2").expect("other operation")
    );
    // turn 与 operation 不互相替代。
    assert_ne!(turn.as_str(), operation.as_str());
}

#[test]
fn identity_derivation_rejects_invalid_sessions_and_keys() {
    assert!(turn_id_for(&SessionId::new(""), "p").is_err());
    assert!(turn_id_for(&SessionId::new(" s "), "p").is_err());
    assert!(turn_id_for(&SessionId::new("s"), "").is_err());
    assert!(operation_id_for(&SessionId::new("s\u{0}"), "p").is_err());
}

#[test]
fn prompt_key_prefers_explicit_identity_and_falls_back_to_content() {
    let mut first = request("session-a", "hello");
    let explicit = prompt_key_for(&first, Some(" message-1 "));
    assert_eq!(explicit, "message-1");
    let auto = prompt_key_for(&first, None);
    assert!(auto.starts_with("auto-"));
    assert_eq!(auto, prompt_key_for(&first, Some("   ")));
    assert_eq!(auto, prompt_key_for(&first, None));
    first.prompt.text = "different".to_owned();
    assert_ne!(auto, prompt_key_for(&first, None));
    // 显式身份不随正文变化：同键异文由登记层冲突拦截。
    assert_eq!(explicit, prompt_key_for(&first, Some("message-1")));
}

#[test]
fn identity_map_registers_links_and_rejects_same_key_different_content() {
    let map = IdentityMap::new();
    let session = SessionId::new("session-a");
    let turn = turn_id_for(&session, "p1").expect("turn");
    let run = RunId::new("run-1");
    let operation = operation_id_for(&session, "p1").expect("operation");
    map.register_prompt(&session, "p1", "fp-1", &turn, &run, &operation)
        .expect("first registration");
    // 同键同文幂等。
    map.register_prompt(&session, "p1", "fp-1", &turn, &run, &operation)
        .expect("idempotent registration");
    assert!(map.matches_prompt(&session, "p1", "fp-1").unwrap());
    assert!(!map.matches_prompt(&session, "new", "fp-2").unwrap());
    assert!(matches!(
        map.matches_prompt(&session, "p1", "fp-2"),
        Err(HostAdapterError::IdentityConflict(_))
    ));
    // 同键异文冲突。
    let conflict = map.register_prompt(&session, "p1", "fp-2", &turn, &run, &operation);
    assert!(matches!(
        conflict,
        Err(HostAdapterError::IdentityConflict(_))
    ));

    assert_eq!(
        map.run_for_prompt(&session, "p1").expect("lookup"),
        Some(run.clone())
    );
    assert_eq!(
        map.turns_for_session(&session).expect("turns"),
        vec![turn.clone()]
    );
    assert_eq!(
        map.current(&session).expect("current"),
        Some((turn.clone(), run.clone()))
    );
    assert!(
        map.has_link("v2_session", "session-a", Some(&turn), None)
            .expect("link query")
    );
    assert!(
        map.has_link("v2_prompt", "p1", Some(&turn), Some(&run))
            .expect("link query")
    );
    assert!(
        !map.has_link("v2_prompt", "p1", None, Some(&RunId::new("run-other")))
            .expect("link query")
    );

    // 第二个 prompt 追加有序 Turn，不覆盖第一个。
    let turn2 = turn_id_for(&session, "p2").expect("turn2");
    let run2 = RunId::new("run-2");
    let operation2 = operation_id_for(&session, "p2").expect("operation2");
    map.register_prompt(&session, "p2", "fp-3", &turn2, &run2, &operation2)
        .expect("second registration");
    assert_eq!(
        map.turns_for_session(&session).expect("turns"),
        vec![turn, turn2]
    );
    let links = map.links_for_session(&session).expect("session links");
    assert!(
        links
            .iter()
            .any(|link| link.legacy_kind == "v2_prompt" && link.legacy_id == "p2")
    );
}

#[test]
fn binding_builder_freezes_host_facts_and_per_input_projection() {
    let builder = BindingBuilder::new(facts()).expect("facts are valid");
    let first = request("session-a", "hello");
    let binding = builder.build(&first).expect("binding builds");
    let again = builder.build(&first).expect("binding builds again");
    assert_eq!(binding, again, "same input must freeze the same binding");
    assert_eq!(
        digest::run_binding_digest(&binding).expect("digest"),
        digest::run_binding_digest(&again).expect("digest")
    );
    binding.validate().expect("binding is valid");

    // 输入配置变化 → 配置摘要变化；宿主事实不变。
    let mut changed = request("session-a", "hello");
    changed.agent_options.presenter.model =
        Some(agent_runtime_contracts::execution_and_scheduling::ModelRef::new("provider", "model"));
    let other = builder.build(&changed).expect("changed binding");
    assert_ne!(binding.config_snapshot_digest, other.config_snapshot_digest);
    assert_eq!(binding.subject_digest, other.subject_digest);
    assert_eq!(binding.tool_catalog_digest, other.tool_catalog_digest);

    // 宿主事实变化 → 绑定摘要变化（新代次重建，不在运行中改写）。
    let mut changed_facts = facts();
    changed_facts.policy_generation = 2;
    let rebuilt = BindingBuilder::new(changed_facts).expect("rebuilt facts");
    let rebuilt_binding = rebuilt.build(&first).expect("rebuilt binding");
    assert_ne!(
        digest::run_binding_digest(&binding).expect("digest"),
        digest::run_binding_digest(&rebuilt_binding).expect("digest")
    );
}

#[test]
fn binding_builder_rejects_invalid_facts_and_limits() {
    let mut bad_digest = facts();
    bad_digest.tool_catalog_digest = Digest {
        algorithm: DigestAlgorithm::Sha256,
        value: "not-hex".to_owned(),
    };
    assert!(BindingBuilder::new(bad_digest).is_err());

    let mut zero_limits = facts();
    zero_limits.default_limits.max_turns = Some(0);
    assert!(BindingBuilder::new(zero_limits).is_err());

    let mut unbounded = facts();
    unbounded.default_limits.max_turns = None;
    unbounded.default_limits.total_time_ms = None;
    assert!(BindingBuilder::new(unbounded).is_err());

    // v2 显式零限额同样拒绝。
    let builder = BindingBuilder::new(facts()).expect("facts");
    let mut zero_request = request("session-a", "hello");
    zero_request.limits.max_turns = Some(0);
    assert!(builder.build(&zero_request).is_err());
}

#[test]
fn limits_mapping_drops_time_default_and_keeps_a_finite_turn_bound() {
    let defaults = RunLimits {
        max_turns: Some(8),
        max_total_tokens: Some(100_000),
        total_time_ms: Some(60_000),
    };
    let limits = LoopLimits::default();
    let merged = map_limits(&limits, &defaults).expect("turn bound applies");
    assert_eq!(merged.max_turns, Some(8));
    assert_eq!(merged.max_total_tokens, Some(100_000));
    assert_eq!(
        merged.total_time_ms, None,
        "human approval must not expire a run by wall clock"
    );
}

#[test]
fn explicit_request_limits_match_the_legacy_runtime_contract() {
    let defaults = RunLimits {
        max_turns: Some(8),
        max_total_tokens: Some(100_000),
        total_time_ms: Some(60_000),
    };
    let mut limits = LoopLimits::default();
    limits.max_turns = Some(3);
    limits.max_tokens = Some(500);
    let merged = map_limits(&limits, &defaults).expect("explicit values win");
    assert_eq!(merged.max_turns, Some(3));
    assert_eq!(merged.max_total_tokens, Some(500));
    assert_eq!(merged.total_time_ms, None);
}

#[test]
fn map_limits_does_not_fold_continuations_into_turn_cap() {
    let defaults = RunLimits {
        max_turns: Some(8),
        max_total_tokens: Some(100_000),
        total_time_ms: None,
    };
    let mut limits = LoopLimits::default();
    limits.max_continuations = Some(0);
    let merged = map_limits(&limits, &defaults).expect("continuations remain independent");
    assert_eq!(merged.max_turns, Some(8));
}
#[test]
fn visibility_mapping_covers_every_run_state() {
    assert_eq!(
        visibility_for_state(RunState::Admitted),
        VisibilityStatus::Busy
    );
    assert_eq!(
        visibility_for_state(RunState::Running),
        VisibilityStatus::Busy
    );
    assert_eq!(
        visibility_for_state(RunState::Committing),
        VisibilityStatus::Busy
    );
    assert_eq!(
        visibility_for_state(RunState::WaitingExternal),
        VisibilityStatus::RequiresAction
    );
    // 恢复／对账／等待外部输入时不得伪造空闲。
    for state in [
        RunState::Recovering,
        RunState::Reconciling,
        RunState::Suspended,
    ] {
        assert_eq!(visibility_for_state(state), VisibilityStatus::Busy);
        assert_ne!(visibility_for_state(state), VisibilityStatus::Idle);
    }
    for terminal in [
        RunTerminal::Completed,
        RunTerminal::Failed,
        RunTerminal::Cancelled,
        RunTerminal::BudgetExceeded,
    ] {
        assert_eq!(
            visibility_for_state(RunState::Terminated(terminal)),
            VisibilityStatus::Idle
        );
    }
}

#[test]
fn control_operation_ids_are_stable_and_kind_separated() {
    let turn = TurnId::new("turn-1");
    let abort = control_operation_id("abort", &turn, "run-1").expect("abort op");
    assert_eq!(
        abort,
        control_operation_id("abort", &turn, "run-1").expect("abort op")
    );
    assert!(abort.as_str().starts_with("abort-"));
    let resume = control_operation_id("resume", &turn, "run-1").expect("resume op");
    assert_ne!(abort, resume);
    let steer = control_operation_id("steer", &turn, "run-1").expect("steer op");
    assert_ne!(abort, steer);
    assert_ne!(resume, steer);
    assert_ne!(
        resume,
        control_operation_id("resume", &turn, "run-1@2").expect("other revision")
    );
}

#[test]
fn model_binding_maps_provider_and_default_route() {
    let mut explicit = request("session-a", "hello");
    explicit.agent_options.presenter.model =
        Some(agent_runtime_contracts::execution_and_scheduling::ModelRef::new("provider", "model"));
    let binding = model_binding(&explicit);
    assert_eq!(binding.logical.provider_id.as_deref(), Some("provider"));
    assert_eq!(binding.logical.model_id, "model");
    assert_eq!(binding.logical, binding.resolved);

    let mut empty_provider = request("session-a", "hello");
    empty_provider.agent_options.presenter.model =
        Some(agent_runtime_contracts::execution_and_scheduling::ModelRef::new("", "model"));
    assert_eq!(model_binding(&empty_provider).logical.provider_id, None);

    let unspecified = request("session-a", "hello");
    let binding = model_binding(&unspecified);
    assert_eq!(binding.logical.provider_id, None);
    assert_eq!(binding.logical.model_id, "default");
}
