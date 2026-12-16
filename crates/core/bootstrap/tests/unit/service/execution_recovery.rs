use super::*;
use agent_runtime_contracts::execution_and_scheduling::{AgentOptions, Prompt};

fn request(id: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        SessionId::new(id),
        Prompt::text("private user input"),
        AgentOptions::new("agent".into(), "assistant"),
    )
}
fn queue(j: &Journal, session: &str, sub: &str, workspace: &str) -> Key {
    j.admit(
        &request(session),
        &SubmissionId::new(sub),
        Some(workspace),
        true,
        None,
    )
    .unwrap()
}
fn checkpoint(j: &Journal, k: &Key, phase: Phase) -> Result<RecoveryReceipt, Error> {
    j.apply(Op::Checkpoint {
        key: k.clone(),
        phase,
        run_id: Some("run".into()),
    })
}
fn tool(j: &Journal, k: &Key, evidence: ToolEvidence) -> Result<RecoveryReceipt, Error> {
    j.apply(Op::Reconcile {
        key: k.clone(),
        run_id: "run".into(),
        call_id: "call".into(),
        evidence,
    })
}

#[test]
fn queued_legacy_request_preserves_model_and_tool_restrictions_after_restart() {
    use agent_runtime_contracts::execution_and_scheduling::{ModelRef, ToolPolicy};

    let dir = tempfile::tempdir().unwrap();
    let old = Journal::open(dir.path()).unwrap();
    let key = queue(&old, "session", "input", "ws");
    let mut expected = request("session");
    expected.agent_options.presenter.model = Some(ModelRef::new("provider", "model"));
    expected.agent_options.presenter.tool_policy = Some(ToolPolicy {
        allow: Some(vec!["Read".into()]),
        deny: vec!["Bash".into()],
        allow_background: Some(false),
        ..Default::default()
    });
    let mut legacy = serde_json::to_value(&expected).unwrap();
    let options = legacy["agent_options"].as_object_mut().unwrap();
    options.remove("presenter");
    let presenter = &expected.agent_options.presenter;
    options.insert("model".into(), serde_json::json!(presenter.model));
    options.insert(
        "tool_policy".into(),
        serde_json::json!(presenter.tool_policy),
    );
    let payload = serde_json::to_vec(&legacy).unwrap();
    old.transaction(|db| {
        db.execute(
            "UPDATE inputs SET payload=? WHERE submission='input'",
            [payload],
        )
        .map_err(unavailable)
    })
    .unwrap();
    drop(old);

    let new = Journal::open(dir.path()).unwrap();
    let ticket = new.apply(Op::Claim { key }).unwrap().key;
    let restored = new.request(&ticket).unwrap();
    assert_eq!(restored, expected);
    let accept = |input: &RunAgentRequest| {
        new.admit(
            input,
            &ticket.submission_id,
            Some("ws"),
            true,
            Some(&ticket),
        )
    };
    assert_eq!(accept(&request("session")), Err(Error::UnsafeResume));
    assert_eq!(accept(&restored), Ok(ticket.clone()));
    assert_eq!(accept(&restored), Err(Error::StaleAttempt));
}

#[test]
fn recovery_rejects_mixed_or_incomplete_agent_option_layouts() {
    let mut saved = serde_json::to_value(request("session")).unwrap();
    let options = &mut saved["agent_options"];
    options["tool_policy"] = serde_json::json!({"allow": []});
    let decode = |value: &serde_json::Value| decode_request(&serde_json::to_vec(value).unwrap());
    assert_eq!(decode(&saved), Err(Error::UnsafeResume));
    saved["agent_options"]
        .as_object_mut()
        .unwrap()
        .remove("presenter");
    assert_eq!(decode(&saved), Err(Error::UnsafeResume));
}

#[test]
fn two_claimants_cannot_deliver_the_same_input_or_change_its_scope() {
    let dir = tempfile::tempdir().unwrap();
    let old = Journal::open(dir.path()).unwrap();
    let k = queue(&old, "session", "input", "ws");
    let j = Journal::open(dir.path()).unwrap();
    assert_eq!(j.candidates().unwrap(), vec![k.clone()]);
    let winners: Vec<_> = std::thread::scope(|scope| {
        let tasks: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| j.apply(Op::Claim { key: k.clone() })))
            .collect();
        tasks
            .into_iter()
            .filter_map(|t| t.join().unwrap().ok())
            .collect()
    });
    assert_eq!(winners.len(), 1);
    let ticket = &winners[0].key;
    assert_eq!(ticket.attempt, 2);
    assert_eq!(
        old.owned(&k.session_id, &k.submission_id),
        Err(Error::StaleAttempt)
    );
    assert_eq!(
        checkpoint(&old, &k, Phase::Running),
        Err(Error::StaleAttempt)
    );
    let req = j.request(ticket).unwrap();
    let accept = |workspace| {
        j.admit(
            &req,
            &ticket.submission_id,
            Some(workspace),
            true,
            Some(ticket),
        )
    };
    assert_eq!(accept("other"), Err(Error::StaleAttempt));
    assert_eq!(accept("ws").unwrap(), ticket.clone());
    assert_eq!(accept("ws"), Err(Error::StaleAttempt));
    checkpoint(&j, ticket, Phase::Running).unwrap();
    tool(&j, ticket, ToolEvidence::Started).unwrap();
    assert!(tool(&j, ticket, ToolEvidence::Started).is_err());
    tool(&j, ticket, ToolEvidence::Completed).unwrap();
    checkpoint(&j, ticket, Phase::Finished).unwrap();
    assert!(!j.protects(&k.session_id).unwrap());
    assert!(tool(&j, ticket, ToolEvidence::Unknown).is_err());
    assert!(
        Journal::open(dir.path())
            .unwrap()
            .candidates()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn ordinary_crashes_pause_only_the_input_even_in_legacy_journals() {
    let dir = tempfile::tempdir().unwrap();
    let old = Journal::open(dir.path()).unwrap();
    for (session, state) in [
        ("model", None),
        ("done", Some(ToolEvidence::Completed)),
        ("denied", Some(ToolEvidence::NotExecuted)),
    ] {
        let key = queue(&old, session, "interrupted", "a");
        checkpoint(&old, &key, Phase::Running).unwrap();
        if let Some(state) = state {
            tool(&old, &key, ToolEvidence::Started).unwrap();
            tool(&old, &key, state).unwrap();
        }
    }
    let consumed = queue(&old, "steer", "consumed", "a");
    checkpoint(&old, &consumed, Phase::Consumed).unwrap();
    old.admit(
        &request("unrecoverable"),
        &"missing".into(),
        Some("a"),
        false,
        None,
    )
    .unwrap();
    // Simulate an existing database already classified by the previous release.
    old.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE inputs SET phase='needs_review',payload=NULL,boot='' WHERE session='model'",
            [],
        )
        .unwrap();
    let queued = queue(&old, "peer", "safe", "a");
    let owner = Journal::open(dir.path()).unwrap();
    assert_eq!(owner.candidates().unwrap(), vec![queued.clone()]);
    let view = quarantine(dir.path(), "a", None).unwrap();
    assert!(view["pending"].as_array().unwrap().is_empty());
    assert!(view["revision"].is_null());
    assert_eq!(view["paused"].as_array().unwrap().len(), 5);
    assert!(!view.to_string().contains("private user input"));
    let state = owner.recovery_status().unwrap();
    assert_eq!(state["needs_review"], 5);
    assert_eq!(state["paused"], 5);
    assert_eq!(state["quarantined_workspaces"], 0);
    let ticket = owner.apply(Op::Claim { key: queued }).unwrap().key;
    assert_eq!(ticket.attempt, 2);
    for sid in [
        "model",
        "done",
        "denied",
        "steer",
        "unrecoverable",
        "peer",
        "new",
    ] {
        let key = queue(&owner, sid, "new-input", "a");
        checkpoint(&owner, &key, Phase::Running).unwrap();
        tool(&owner, &key, ToolEvidence::Started).unwrap();
        tool(&owner, &key, ToolEvidence::Completed).unwrap();
        checkpoint(&owner, &key, Phase::Finished).unwrap();
    }
    let rev = view["paused"][0]["revision"].as_u64().unwrap();
    assert!(manual_resume(dir.path(), "a", rev).is_err());
    assert!(quarantine(dir.path(), "a", Some(rev)).is_err());
    assert!(dismiss(dir.path(), "b", rev).is_err());
    let guard = super::super::lock_data_dir(dir.path()).unwrap();
    assert!(dismiss(dir.path(), "a", rev).is_err());
    drop(guard);
    assert!(owner.protects(&"model".into()).unwrap());
    assert_eq!(dismiss(dir.path(), "a", rev).unwrap()["dismissed"], 1);
    assert!(!owner.protects(&"model".into()).unwrap());
    assert!(dismiss(dir.path(), "a", rev).is_err());
    assert_eq!(owner.recovery_status().unwrap()["paused"], 4);
}

#[test]
fn unconfirmed_writes_block_admission_claim_and_effects_but_clear_preserves_paused_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let old = Journal::open(dir.path()).unwrap();
    let paused = queue(&old, "paused", "task", "a");
    checkpoint(&old, &paused, Phase::Running).unwrap();
    let safe = queue(&old, "queued", "next", "a");
    let expired = queue(&old, "expired", "old", "a");
    old.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE inputs SET created=unixepoch()-1801 WHERE session='expired'",
            [],
        )
        .unwrap();
    let j = Journal::open(dir.path()).unwrap();
    assert_eq!(j.candidates().unwrap(), vec![safe.clone()]);
    let active = queue(&j, "running", "other", "a");
    checkpoint(&j, &active, Phase::Running).unwrap();
    let waiting = queue(&j, "waiting", "queued", "a");
    let writes = ["first", "second"].map(|sid| {
        let key = queue(&j, sid, "write", "a");
        checkpoint(&j, &key, Phase::Running).unwrap();
        tool(&j, &key, ToolEvidence::Started).unwrap();
        key
    });
    for key in &writes {
        tool(&j, key, ToolEvidence::Unknown).unwrap();
    }
    let view = quarantine(dir.path(), "a", None).unwrap();
    assert_eq!(view["pending"].as_array().unwrap().len(), 2);
    assert_eq!(view["paused"].as_array().unwrap().len(), 1);
    let stale = view["revision"].as_u64().unwrap();
    let expired_rev = view["pending_manual"][0]["revision"].as_u64().unwrap();
    assert!(manual_resume(dir.path(), "a", expired_rev).is_err());
    assert!(j.apply(Op::Claim { key: safe.clone() }).is_err());
    assert!(checkpoint(&j, &waiting, Phase::Running).is_err());
    assert!(tool(&j, &active, ToolEvidence::Started).is_err());
    assert!(!j.admit_effect("running", "run", "c", "test", &serde_json::json!({})));
    assert!(
        j.admit(&request("new"), &"x".into(), Some("a"), true, None)
            .is_err()
    );
    queue(&j, "elsewhere", "x", "b");
    // The highest sequence stays the same when a late receipt settles the first write.
    tool(&j, &writes[0], ToolEvidence::Completed).unwrap();
    assert!(quarantine(dir.path(), "a", Some(stale)).is_err());
    let next = quarantine(dir.path(), "a", None).unwrap();
    assert_eq!(next["pending"].as_array().unwrap().len(), 1);
    assert_eq!(next["pending"][0]["session"], "second");
    assert_eq!(next["paused"].as_array().unwrap().len(), 2);
    assert_eq!(j.recovery_status().unwrap()["quarantined_workspaces"], 1);
    let rev = next["revision"].as_u64().unwrap();
    assert!(dismiss(dir.path(), "a", rev).is_err());
    assert_eq!(
        quarantine(dir.path(), "a", Some(rev)).unwrap()["cleared"],
        1
    );
    assert!(quarantine(dir.path(), "a", Some(rev)).is_err());
    assert!(j.protects(&paused.session_id).unwrap());
    assert!(j.protects(&writes[0].session_id).unwrap());
    assert!(!j.protects(&writes[1].session_id).unwrap());
    assert!(j.protects(&expired.session_id).unwrap());
    assert_eq!(
        manual_resume(dir.path(), "a", expired_rev).unwrap()["queued"],
        1
    );
    assert_eq!(j.apply(Op::Claim { key: safe }).unwrap().key.attempt, 2);
    assert!(checkpoint(&j, &waiting, Phase::Running).is_ok());
    assert!(tool(&j, &writes[1], ToolEvidence::Completed).is_err());
}

#[test]
fn each_unresolved_call_requires_its_own_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::open(dir.path()).unwrap();
    let k = queue(&j, "s", "input", "a");
    checkpoint(&j, &k, Phase::Running).unwrap();
    let ack = |name: &str, evidence| {
        j.apply(Op::Reconcile {
            key: k.clone(),
            run_id: "run".into(),
            call_id: name.to_owned(),
            evidence,
        })
    };
    for call in ["a", "b"] {
        ack(call, ToolEvidence::Started).unwrap();
    }
    ack("a", ToolEvidence::Unknown).unwrap();
    ack("a", ToolEvidence::Completed).unwrap();
    assert_eq!(j.recovery_status().unwrap()["unresolved_tools"], 1);
    assert!(
        j.admit(&request("next"), &"x".into(), Some("a"), true, None)
            .is_err()
    );
    ack("b", ToolEvidence::NotExecuted).unwrap();
    assert_eq!(j.recovery_status().unwrap()["paused"], 1);
    queue(&j, "next", "x", "a");
    assert!(checkpoint(&j, &k, Phase::Running).is_err());
}

#[test]
fn interrupted_tool_quarantines_only_its_workspace_and_does_not_replay() {
    let dir = tempfile::tempdir().unwrap();
    let old = Journal::open(dir.path()).unwrap();
    let k = queue(&old, "s", "input", "ws");
    checkpoint(&old, &k, Phase::Running).unwrap();
    tool(&old, &k, ToolEvidence::Started).unwrap();
    let j = Journal::open(dir.path()).unwrap();
    assert!(j.candidates().unwrap().is_empty());
    assert!(j.protects(&k.session_id).unwrap());
    assert!(
        j.admit(&request("other"), &"input".into(), Some("ws"), true, None)
            .is_err()
    );
    queue(&j, "other", "input", "other");
    assert!(tool(&j, &k, ToolEvidence::Completed).is_err());
    assert!(j.apply(Op::Claim { key: k }).is_err());
}

#[test]
fn uncertain_and_late_tool_results_never_authorize_a_second_execution() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::open(dir.path()).unwrap();
    let k = queue(&j, "s", "i", "ws");
    checkpoint(&j, &k, Phase::Running).unwrap();
    assert!(tool(&j, &k, ToolEvidence::Completed).is_err());
    tool(&j, &k, ToolEvidence::Started).unwrap();
    assert_eq!(
        tool(&j, &k, ToolEvidence::Unknown).unwrap().phase,
        Phase::NeedsReview
    );
    assert!(checkpoint(&j, &k, Phase::Finished).is_err());
    assert_eq!(
        tool(&j, &k, ToolEvidence::Completed).unwrap().phase,
        Phase::NeedsReview
    );
    assert!(tool(&j, &k, ToolEvidence::Started).is_err());
    assert!(tool(&j, &k, ToolEvidence::NotExecuted).is_err());
}

#[test]
fn timed_out_cancelled_steered_and_device_inputs_are_not_auto_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::open(dir.path()).unwrap();
    let k = queue(&j, "expired", "old", "ws");
    j.db.lock()
        .unwrap()
        .execute("UPDATE inputs SET created=unixepoch()-1801", [])
        .unwrap();
    let cancelled = queue(&j, "cancelled", "i", "other");
    j.apply(Op::Checkpoint {
        key: cancelled.clone(),
        phase: Phase::Cancelled,
        run_id: None,
    })
    .unwrap();
    let consumed = queue(&j, "steered", "i", "another");
    checkpoint(&j, &consumed, Phase::Consumed).unwrap();
    j.admit(&request("remote"), &"r".into(), Some("remote"), false, None)
        .unwrap();
    let new = Journal::open(dir.path()).unwrap();
    assert!(new.candidates().unwrap().is_empty());
    assert!(new.protects(&k.session_id).unwrap());
    assert!(!new.protects(&cancelled.session_id).unwrap());
    assert!(new.apply(Op::Claim { key: k }).is_err());
    assert_eq!(
        new.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM inputs WHERE payload IS NOT NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    let status = quarantine(dir.path(), "ws", None).unwrap();
    let rev = status["pending_manual"][0]["revision"].as_u64().unwrap();
    assert!(manual_resume(dir.path(), "other", rev).is_err());
    manual_resume(dir.path(), "ws", rev).unwrap();
    assert!(manual_resume(dir.path(), "ws", rev).is_err());
    let next = Journal::open(dir.path()).unwrap();
    let key = next.candidates().unwrap().pop().unwrap();
    assert_eq!(key.session_id, SessionId::new("expired"));
    assert_eq!(next.apply(Op::Claim { key }).unwrap().key.attempt, 2);
}

#[test]
fn quarantine_clear_is_offline_revision_checked_and_never_replays() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::open(dir.path()).unwrap();
    let k = queue(&j, "s", "i", "a");
    checkpoint(&j, &k, Phase::Running).unwrap();
    tool(&j, &k, ToolEvidence::Started).unwrap();
    tool(&j, &k, ToolEvidence::Unknown).unwrap();
    let view = quarantine(dir.path(), "a", None).unwrap();
    assert!(!view.to_string().contains("private user input"));
    let revision = view["revision"].as_u64().unwrap();
    assert!(quarantine(dir.path(), "a", Some(revision + 1)).is_err());
    let guard = super::super::lock_data_dir(dir.path()).unwrap();
    assert!(quarantine(dir.path(), "a", Some(revision)).is_err());
    drop(guard);
    assert_eq!(
        quarantine(dir.path(), "a", Some(revision)).unwrap()["cleared"],
        1
    );
    assert!(quarantine(dir.path(), "a", Some(revision)).is_err());
    assert!(j.apply(Op::Claim { key: k }).is_err());
    queue(&j, "other", "i", "a");
}

#[test]
fn recovery_policy_enforces_the_design_bounds() {
    let dir = tempfile::tempdir().unwrap();
    for age in [0, 59, 60, 1800, 86400, 86401] {
        let policy = serde_json::json!({"recovery":{"max_auto_resume_age_seconds":age}});
        std::fs::write(dir.path().join("host.json"), policy.to_string()).unwrap();
        assert_eq!(
            Journal::open(dir.path()).is_ok(),
            (60..=86400).contains(&age)
        );
    }
}

#[test]
fn interrupted_owner_is_not_a_successful_upgrade_and_cannot_ack_its_successor() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::open(dir.path()).unwrap();
    assert_eq!(
        j.recovery_status().unwrap()["previous_shutdown_unconfirmed"],
        false
    );
    let task = queue(&j, "target", "accepted", "own-scope");
    checkpoint(&j, &task, Phase::Running).unwrap();
    tool(&j, &task, ToolEvidence::Started).unwrap();
    let next = Journal::open(dir.path()).unwrap();
    assert!(j.confirm_shutdown().is_err());
    assert!(next.candidates().unwrap().is_empty());
    let state = next.recovery_status().unwrap();
    assert_eq!(state["previous_shutdown_unconfirmed"], true);
    assert_eq!(state["unresolved_tools"], 1);
    assert_eq!(state["needs_review"], 1);
    next.confirm_shutdown().unwrap();
    let third = Journal::open(dir.path()).unwrap();
    assert_eq!(
        third.recovery_status().unwrap()["previous_shutdown_unconfirmed"],
        false
    );
    assert_eq!(third.recovery_status().unwrap()["unresolved_tools"], 1);
}

#[test]
fn required_extensions_gate_only_the_dependent_workspace_and_its_resumes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().to_string_lossy().into_owned();
    let key = core_runtime_services::event_scopes::normalize_workspace(&path).unwrap();
    std::fs::write(
        temp.path().join("host.json"),
        serde_json::json!({
            "required_workspace_extensions":{(path):["one","two"]}
        })
        .to_string(),
    )
    .unwrap();
    let j = Journal::open(temp.path()).unwrap();
    assert_eq!(j.requirements.unavailable(), 1);
    assert!(
        !j.requirements
            .needs_preflight(&["optional".to_owned()].into())
    );
    assert!(j.requirements.needs_preflight(&["one".to_owned()].into()));
    j.requirements.publish(["one".to_owned()].into()).unwrap();
    assert!(
        j.admit(&request("a"), &"blocked".into(), Some(&key), true, None)
            .is_err()
    );
    queue(&j, "b", "independent", "other-workspace");
    j.requirements
        .publish(["one".to_owned(), "two".to_owned()].into())
        .unwrap();
    let waiting = queue(&j, "a", "allowed", &key);
    let restart = Journal::open(temp.path()).unwrap();
    assert!(matches!(
        restart.apply(Op::Claim {
            key: waiting.clone()
        }),
        Err(Error::UnsafeResume)
    ));
    restart
        .requirements
        .publish(["one".to_owned(), "two".to_owned()].into())
        .unwrap();
    assert!(restart.apply(Op::Claim { key: waiting }).is_ok());
}

use core_runtime_services::recovery::{TurnPoint, with_turn_boundary};

fn with_turn_point<T>(point: TurnPoint, operation: impl FnOnce() -> T) -> T {
    with_turn_boundary(TurnBoundary::Prepare(point), operation)
}

fn point(digest: &str) -> TurnPoint {
    TurnPoint {
        digest: digest.to_owned(),
        turns: 1,
        tokens: 25,
        tools: 1,
        completed_calls: vec!["call".to_owned()],
    }
}

#[test]
fn recovery_accepts_only_lossless_text_from_the_wire_or_native_api() {
    use agent_runtime_contracts::execution_and_scheduling::PromptPart;
    let mut p = Prompt::text("first\nsecond");
    assert!(plain_text(&p));
    p.parts = ["first", "  ", "second"]
        .map(|text| PromptPart::Text {
            text: text.to_owned(),
        })
        .into();
    assert!(plain_text(&p));
    p.text.push('!');
    assert!(!plain_text(&p));
    p.text.pop();
    p.parts.push(PromptPart::Subtask {
        description: Some("additional".to_owned()),
        extras: Default::default(),
    });
    assert!(!plain_text(&p));
}

#[test]
fn crash_after_tool_result_resumes_once_with_remaining_limits_and_matching_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let first = Journal::open(dir.path()).unwrap();
    let mut req = request("session");
    req.limits.max_turns = Some(3);
    req.limits.max_continuations = Some(2);
    req.limits.max_tool_calls = Some(4);
    req.limits.max_tokens = Some(100);
    let k = first
        .admit(&req, &"input".into(), Some("ws"), true, None)
        .unwrap();
    checkpoint(&first, &k, Phase::Running).unwrap();
    tool(&first, &k, ToolEvidence::Started).unwrap();
    let mut missing = point("transcript");
    missing.completed_calls.clear();
    assert_eq!(
        with_turn_point(missing, || checkpoint(&first, &k, Phase::Waiting)),
        Err(Error::UnsafeResume)
    );
    let mut exhausted = point("transcript");
    exhausted.tokens = 100;
    assert_eq!(
        with_turn_point(exhausted, || checkpoint(&first, &k, Phase::Waiting)),
        Err(Error::UnsafeResume)
    );
    with_turn_point(point("transcript"), || {
        checkpoint(&first, &k, Phase::Waiting)
    })
    .unwrap();
    assert_eq!(
        first
            .db
            .lock()
            .unwrap()
            .query_row("SELECT state FROM evidence", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "completed"
    );
    // Boot two crashes after claim and before the loop is handed the input.
    let second = Journal::open(dir.path()).unwrap();
    assert_eq!(
        checkpoint(&first, &k, Phase::Running),
        Err(Error::StaleAttempt)
    );
    assert_eq!(second.candidates().unwrap(), [k.clone()]);
    let ticket = second.apply(Op::Claim { key: k }).unwrap().key;
    let third = Journal::open(dir.path()).unwrap();
    assert_eq!(third.candidates().unwrap(), [ticket.clone()]);
    let key = third.apply(Op::Claim { key: ticket }).unwrap().key;
    let resumed = third.request(&key).unwrap();
    assert_eq!(resumed.steer, Some(false));
    assert_eq!(resumed.limits.max_turns, Some(2));
    assert_eq!(resumed.limits.max_continuations, Some(1));
    assert_eq!(resumed.limits.max_tool_calls, Some(3));
    assert_eq!(resumed.limits.max_tokens, Some(75));
    third
        .admit(&resumed, &key.submission_id, Some("ws"), true, Some(&key))
        .unwrap();
    checkpoint(&third, &key, Phase::Running).unwrap();
    with_turn_boundary(TurnBoundary::Verify(Some("transcript".into())), || {
        checkpoint(&third, &key, Phase::Running)
    })
    .unwrap();
    // A provider request may be chargeable after this boundary.
    with_turn_boundary(TurnBoundary::Dispatch, || {
        checkpoint(&third, &key, Phase::Running)
    })
    .unwrap();
    let next = Journal::open(dir.path()).unwrap();
    assert!(next.candidates().unwrap().is_empty());
    assert_eq!(next.recovery_status().unwrap()["needs_review"], 1);
}

#[test]
fn changed_transcript_and_inflight_model_never_get_a_second_permit() {
    for changed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::open(dir.path()).unwrap();
        let k = queue(&j, "session", "input", "ws");
        checkpoint(&j, &k, Phase::Running).unwrap();
        let mut saved = point("saved");
        saved.tools = 0;
        saved.completed_calls.clear();
        with_turn_point(saved, || checkpoint(&j, &k, Phase::Waiting)).unwrap();
        if !changed {
            with_turn_boundary(TurnBoundary::Dispatch, || {
                checkpoint(&j, &k, Phase::Running)
            })
            .unwrap();
        }
        let recovered = Journal::open(dir.path()).unwrap();
        let queued = recovered.candidates().unwrap();
        if changed {
            assert_eq!(queued.len(), 1);
            let key = recovered.apply(Op::Claim { key: k }).unwrap().key;
            let req = recovered.request(&key).unwrap();
            recovered
                .admit(&req, &key.submission_id, Some("ws"), true, Some(&key))
                .unwrap();
            checkpoint(&recovered, &key, Phase::Running).unwrap();
            let receipt = with_turn_boundary(TurnBoundary::Verify(Some("modified".into())), || {
                checkpoint(&recovered, &key, Phase::Running)
            })
            .unwrap();
            assert_eq!(receipt.phase, Phase::NeedsReview);
            assert!(checkpoint(&recovered, &key, Phase::Running).is_err());
        } else {
            assert!(queued.is_empty());
        }
        assert_eq!(recovered.recovery_status().unwrap()["needs_review"], 1);
        assert_eq!(recovered.recovery_status().unwrap()["paused"], 1);
        queue(&recovered, "unrelated", "fresh", "ws");
        assert_eq!(
            recovered
                .db
                .lock()
                .unwrap()
                .query_row("SELECT count(*) FROM turn_points", [], |r| r
                    .get::<_, u64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn only_one_successful_result_bound_to_the_original_attempt_can_settle_a_call() {
    use context_management_contracts::{
        ToolCallId,
        session::{ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt},
    };
    use core_runtime_services::recovery::{TOOL_RECEIPT_META, tool_receipt};
    let mut user = Message::User(ConversationMessage::new(vec![MessageBlock::Text {
        text: "do".into(),
    }]));
    user.head_mut().id.0 = "input".into();
    let call = Message::Assistant(ConversationMessage::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::new("call"),
        name: "save".into(),
        input: serde_json::json!({}),
    }]));
    let mut result = Message::Tool(ConversationMessage::new(vec![MessageBlock::ToolResult {
        tool_use_id: ToolCallId::new("call"),
        content: serde_json::json!("saved"),
        is_error: false,
    }]));
    let tag = tool_receipt("s", "input", 2, "r", "call");
    result
        .head_mut()
        .meta
        .insert(TOOL_RECEIPT_META.into(), serde_json::Value::String(tag));
    let mut messages = vec![user, call, result];
    let receipts = SessionReceipts::for_attempt(&messages, "s", "input", 2, "r");
    assert_eq!(receipts.lookup("call"), ToolReceipt::Confirmed);
    assert_eq!(receipts.lookup("absent"), ToolReceipt::Missing);
    // A failed sibling remains unconfirmed and does not erase the successful call.
    messages.push(Message::Assistant(ConversationMessage::new(vec![
        MessageBlock::ToolUse {
            id: ToolCallId::new("sibling"),
            name: "save".into(),
            input: serde_json::json!({}),
        },
    ])));
    messages.push(Message::Tool(ConversationMessage::new(vec![
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("sibling"),
            content: serde_json::json!("timeout"),
            is_error: true,
        },
    ])));
    let receipts = SessionReceipts::for_attempt(&messages, "s", "input", 2, "r");
    assert_eq!(receipts.lookup("call"), ToolReceipt::Confirmed);
    assert_eq!(receipts.lookup("absent"), ToolReceipt::Missing);
    assert_eq!(receipts.lookup("sibling"), ToolReceipt::Conflict);
    messages.truncate(3);
    for (session, attempt, run) in [("s", 1, "r"), ("other", 2, "r"), ("s", 2, "later")] {
        assert_eq!(
            SessionReceipts::for_attempt(&messages, session, "input", attempt, run).lookup("call"),
            ToolReceipt::Conflict
        );
    }
    messages.push(messages[0].clone());
    assert_eq!(
        SessionReceipts::for_attempt(&messages, "s", "input", 2, "r").lookup("call"),
        ToolReceipt::Conflict
    );
    messages.pop();
    messages.push(messages.last().unwrap().clone());
    assert_eq!(
        SessionReceipts::for_attempt(&messages, "s", "input", 2, "r").lookup("call"),
        ToolReceipt::Conflict
    );
    messages.pop();
    messages[2].head_mut().is_persist = false;
    assert_eq!(
        SessionReceipts::for_attempt(&messages, "s", "input", 2, "r").lookup("call"),
        ToolReceipt::Missing
    );
    messages[2].head_mut().is_persist = true;
    messages[2].head_mut().meta.clear();
    assert_eq!(
        SessionReceipts::for_attempt(&messages, "s", "input", 2, "r").lookup("call"),
        ToolReceipt::Conflict
    );
}

fn park_ready(journal: &Journal, sid: &str) -> Key {
    let key = queue(journal, sid, "start", "ws");
    checkpoint(journal, &key, Phase::Running).unwrap();
    let point = TurnPoint {
        digest: format!("digest-{sid}"),
        turns: 0,
        tokens: 0,
        tools: 0,
        completed_calls: vec![],
    };
    with_turn_point(point, || checkpoint(journal, &key, Phase::Waiting)).unwrap();
    key
}

fn poll_dispatch(journal: &Journal, key: &Key) -> Phase {
    with_turn_boundary(TurnBoundary::Dispatch, || {
        checkpoint(journal, key, Phase::Running)
    })
    .unwrap()
    .phase
}

#[test]
fn handoff_withdrawal_and_expiry_resume_the_same_attempt_without_requeueing() {
    for expire in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::open(dir.path()).unwrap();
        let key = park_ready(&j, "paused");
        j.request_handoff(Some(tokio::time::Instant::now() + Duration::from_secs(30)));
        assert_eq!(poll_dispatch(&j, &key), Phase::Waiting);
        assert_eq!(poll_dispatch(&j, &key), Phase::Waiting);
        assert!(!j.commit_handoff(&["other".into()], &[1; 32], || true));
        // Lose the launcher's ticket after the transaction's updates, before COMMIT.
        assert!(!j.commit_handoff(&["paused".into()], &[1; 32], || false));
        j.request_handoff(expire.then(tokio::time::Instant::now));
        assert_eq!(poll_dispatch(&j, &key), Phase::Running);
        assert_eq!(
            j.owned(&key.session_id, &key.submission_id).unwrap(),
            Some(key.clone())
        );
        assert!(j.candidates().unwrap().is_empty());
        checkpoint(&j, &key, Phase::Finished).unwrap();
        let next = Journal::open(dir.path()).unwrap();
        assert!(next.candidates().unwrap().is_empty());
        assert_eq!(next.recovery_status().unwrap()["needs_review"], 0);
    }
}

#[test]
fn handoff_blocks_inflight_tools_and_suspends_only_after_all_sessions_acknowledge() {
    let dir = tempfile::tempdir().unwrap();
    let old = Journal::open(dir.path()).unwrap();
    let keys = (0..16)
        .map(|i| park_ready(&old, &format!("session-{i}")))
        .collect::<Vec<_>>();
    let sessions = keys
        .iter()
        .map(|key| key.session_id.to_string())
        .collect::<Vec<_>>();
    let active = queue(&old, "tool", "tool", "ws");
    checkpoint(&old, &active, Phase::Running).unwrap();
    tool(&old, &active, ToolEvidence::Started).unwrap();
    old.request_handoff(Some(tokio::time::Instant::now() + Duration::from_secs(30)));
    for key in &keys {
        assert_eq!(poll_dispatch(&old, key), Phase::Waiting);
    }
    assert!(!old.commit_handoff(&sessions, &[1; 32], || true));
    tool(&old, &active, ToolEvidence::Completed).unwrap();
    assert!(!old.commit_handoff(&sessions, &[1; 32], || true));
    checkpoint(&old, &active, Phase::Finished).unwrap();
    let queued = queue(&old, "queued", "input", "ws");
    assert!(!old.commit_handoff(&sessions[..15], &[1; 32], || true));
    assert!(old.commit_handoff(&sessions, &[1; 32], || true));
    assert!(
        old.admit(&request("late"), &"late".into(), Some("ws"), true, None)
            .is_err()
    );
    for key in &keys {
        assert_eq!(poll_dispatch(&old, key), Phase::Queued);
        assert!(checkpoint(&old, key, Phase::Cancelled).is_err());
        assert!(checkpoint(&old, key, Phase::Finished).is_err());
    }
    old.confirm_shutdown().unwrap();
    let next = Journal::open(dir.path()).unwrap();
    let pending = next.candidates().unwrap();
    assert_eq!(&pending[..16], keys.as_slice());
    assert_eq!(pending.last(), Some(&queued));
    assert_eq!(pending.len(), 17);
    for key in pending {
        let ticket = next.apply(Op::Claim { key: key.clone() }).unwrap().key;
        assert_eq!(ticket.attempt, 2);
        assert!(next.apply(Op::Claim { key }).is_err());
    }
    assert!(next.candidates().unwrap().is_empty());
}

#[test]
fn cancellation_while_parked_beats_recovery_and_never_runs_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let old = Journal::open(dir.path()).unwrap();
    let k = park_ready(&old, "cancel");
    old.request_handoff(Some(tokio::time::Instant::now() + Duration::from_secs(30)));
    assert_eq!(poll_dispatch(&old, &k), Phase::Waiting);
    checkpoint(&old, &k, Phase::Cancelled).unwrap();
    assert!(!old.commit_handoff(&["cancel".into()], &[1; 32], || true));
    assert!(old.commit_handoff(&[], &[1; 32], || true));
    assert!(
        Journal::open(dir.path())
            .unwrap()
            .candidates()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn timeout_and_commit_have_one_winner_bound_to_the_boot_and_exact_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let first = Journal::open(path).unwrap();
    let owner = handoff_owner(path).unwrap().unwrap();
    first.request_handoff(Some(tokio::time::Instant::now() + Duration::from_secs(30)));
    assert!(!committed_or_withdraw(path, &owner, &[1; 32]).unwrap());
    assert!(!first.commit_handoff(&[], &[1; 32], || true));
    assert!(first.commit_handoff(&[], &[2; 32], || true));
    assert!(!committed_or_withdraw(path, &owner, &[1; 32]).unwrap());
    assert!(committed_or_withdraw(path, &owner, &[2; 32]).unwrap());
    first.confirm_shutdown().unwrap();
    assert!(committed_or_withdraw(path, &owner, &[2; 32]).unwrap());
    let second = Journal::open(path).unwrap();
    let replacement = handoff_owner(path).unwrap().unwrap();
    assert_ne!(owner, replacement);
    assert!(!committed_or_withdraw(path, &owner, &[2; 32]).unwrap());
    assert!(!first.commit_handoff(&[], &[3; 32], || true));
    second.request_handoff(Some(tokio::time::Instant::now() + Duration::from_secs(30)));
    assert!(second.commit_handoff(&[], &[3; 32], || true));
    assert!(committed_or_withdraw(path, &replacement, &[3; 32]).unwrap());
}

#[test]
fn racing_timeout_cannot_both_cancel_and_detach_a_paused_loop() {
    for _ in 0..12 {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::open(dir.path()).unwrap();
        let owner = handoff_owner(dir.path()).unwrap().unwrap();
        let key = park_ready(&j, "race");
        j.request_handoff(Some(tokio::time::Instant::now() + Duration::from_secs(30)));
        assert_eq!(poll_dispatch(&j, &key), Phase::Waiting);
        let barrier = std::sync::Barrier::new(2);
        let accepted = std::thread::scope(|scope| {
            let withdrawal = scope.spawn(|| {
                barrier.wait();
                committed_or_withdraw(dir.path(), &owner, &[9; 32]).unwrap()
            });
            barrier.wait();
            let accepted = j.commit_handoff(&["race".into()], &[9; 32], || true);
            assert_eq!(accepted, withdrawal.join().unwrap());
            accepted
        });
        j.request_handoff(None);
        assert_eq!(
            poll_dispatch(&j, &key),
            if accepted {
                Phase::Queued
            } else {
                Phase::Running
            }
        );
    }
}

#[tokio::test]
async fn device_recovery_does_not_gain_launcher_authority_or_survive_revocation() {
    use crate::device_credentials::{TokenScope, token_digest};
    use codeagent_plugin_session_management::storage::SqliteStore;
    for revoke_device in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory().unwrap();
        let devices =
            codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
        devices
            .register_device("fixture", "local-user", "keychain:fixture")
            .unwrap();
        let token = devices
            .issue_token("fixture", &[TokenScope::Write], Duration::from_secs(120))
            .unwrap();
        let grant = DeviceAdmission {
            owner: "local-user".to_owned(),
            digest: token_digest(token.expose_secret()),
        };
        let old = Journal::open(dir.path())
            .unwrap()
            .with_device_store(store.clone());
        let k = with_device_admission(Some(grant.clone()), async {
            queue(&old, "device", "input", "ws")
        })
        .await;
        let fresh = Journal::open(dir.path()).unwrap().with_device_store(store);
        let ticket = fresh.apply(Op::Claim { key: k }).unwrap().key;
        let req = fresh.request(&ticket).unwrap();
        let accept = || fresh.admit(&req, &ticket.submission_id, Some("ws"), true, Some(&ticket));
        assert_eq!(accept(), Err(Error::UnsafeResume));
        let mismatched = DeviceAdmission {
            owner: "other".to_owned(),
            ..grant.clone()
        };
        assert_eq!(
            with_device_admission(Some(mismatched), async { accept() }).await,
            Err(Error::UnsafeResume)
        );
        with_device_admission(Some(grant), async { accept() })
            .await
            .unwrap();
        checkpoint(&fresh, &ticket, Phase::Running).unwrap();
        tool(&fresh, &ticket, ToolEvidence::Started).unwrap();
        let permit = || fresh.transaction(|db| fresh.check_effect_grant(db, "device", "run"));
        permit().unwrap();
        assert!(
            fresh
                .transaction(|db| fresh.check_effect_grant(db, "device", "stale"))
                .is_err()
        );
        if revoke_device {
            assert!(devices.revoke_device("fixture").unwrap());
        } else {
            assert!(devices.revoke_token(&token.token_id).unwrap());
        }
        assert_eq!(permit(), Err(Error::UnsafeResume));
        tool(&fresh, &ticket, ToolEvidence::NotExecuted).unwrap();
        let retry = fresh.apply(Op::Reconcile {
            key: ticket.clone(),
            run_id: "run".into(),
            call_id: "other".into(),
            evidence: ToolEvidence::Started,
        });
        assert_eq!(retry, Err(Error::UnsafeResume));
    }
}

#[tokio::test]
async fn retired_dispatch_journal_cannot_keep_the_owner_lock_or_admit_effects() {
    let dir = tempfile::tempdir().unwrap();
    let service = crate::LocalService::open(dir.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let journal = service.state.host.execution_recovery.clone().unwrap();
    assert!(crate::service::lock_data_dir(dir.path()).is_err());
    service.serve_until(async {}).await.unwrap();
    assert_eq!(journal.transaction(|_| Ok(())), Err(Error::StaleAttempt));
    let _next = crate::service::lock_data_dir(dir.path()).unwrap();
    assert!(!journal.admit_effect("stale", "run", "call", "Read", &serde_json::json!({})));
}

fn approval_wait(j: &Journal, key: &Key, tokens: u64) -> Result<RecoveryReceipt, Error> {
    with_turn_boundary(
        TurnBoundary::AwaitApproval {
            point: TurnPoint {
                digest: "transcript".into(),
                turns: 0,
                tokens,
                tools: 0,
                completed_calls: Vec::new(),
            },
            call: "call".into(),
            proof: serde_json::json!({"tool":{"arguments":"one write","approval_id":"stale"},"location":{"message_id":"reply"}}),
        },
        || checkpoint(j, key, Phase::Waiting),
    )
}

fn approval_setup(j: &Journal) -> Key {
    let mut req = request("s");
    req.limits.max_turns = Some(2);
    req.limits.max_tokens = Some(70);
    req.limits.max_tool_calls = Some(1);
    let key = j
        .admit(&req, &"input".into(), Some("ws"), true, None)
        .unwrap();
    checkpoint(j, &key, Phase::Running).unwrap();
    tool(j, &key, ToolEvidence::Started).unwrap();
    assert_eq!(approval_wait(j, &key, 32).unwrap().phase, Phase::Waiting);
    key
}

fn approval_resolve(j: &Journal, key: &Key) -> Result<RecoveryReceipt, Error> {
    with_turn_boundary(TurnBoundary::ResolveApproval("call".into()), || {
        checkpoint(j, key, Phase::Running)
    })
}

fn approval_claim(j: &Journal, expected: &Key) -> Key {
    assert_eq!(j.candidates().unwrap(), [expected.clone()]);
    let key = j
        .apply(Op::Claim {
            key: expected.clone(),
        })
        .unwrap()
        .key;
    let req = j.request(&key).unwrap();
    assert_eq!(req.limits.max_tokens, Some(38));
    assert_eq!(req.limits.max_turns, Some(2));
    assert_eq!(req.limits.max_tool_calls, Some(1));
    j.admit(&req, &key.submission_id, Some("ws"), true, Some(&key))
        .unwrap();
    checkpoint(j, &key, Phase::Running).unwrap();
    key
}

fn approval_verify(j: &Journal, key: &Key, digest: &str) -> Result<serde_json::Value, Error> {
    let slot = Arc::new(std::sync::OnceLock::new());
    with_turn_boundary(
        TurnBoundary::VerifyApproval {
            digest: digest.to_owned(),
            call: "call".into(),
            proof: slot.clone(),
        },
        || checkpoint(j, key, Phase::Running),
    )?;
    slot.get().cloned().ok_or(Error::UnsafeResume)
}

fn start_switch(j: &Journal) {
    j.request_handoff(Some(tokio::time::Instant::now() + Duration::from_secs(60)));
}

#[test]
fn twice_transferred_approval_reopens_without_charging_or_granting_the_tool_twice() {
    let dir = tempfile::tempdir().unwrap();
    let mut owner = Journal::open(dir.path()).unwrap();
    let mut k = approval_setup(&owner);
    for round in 1..=2 {
        start_switch(&owner);
        assert!(!owner.commit_handoff(&[], &[round; 32], || true));
        assert!(!owner.commit_handoff(&["s".into()], &[round; 32], || false));
        assert!(owner.committed_dialogs(&[round; 32]).unwrap().is_empty());
        assert!(owner.commit_handoff(&["s".into()], &[round; 32], || true));
        assert!(owner.committed_dialogs(&[90; 32]).unwrap().is_empty());
        assert_eq!(
            owner.committed_dialogs(&[round; 32]).unwrap(),
            vec![("s".to_owned(), "stale".to_owned())]
        );
        assert_eq!(approval_resolve(&owner, &k).unwrap().phase, Phase::Queued);
        assert!(tool(&owner, &k, ToolEvidence::Completed).is_err());
        assert!(checkpoint(&owner, &k, Phase::Cancelled).is_err());
        owner = Journal::open(dir.path()).unwrap();
        k = approval_claim(&owner, &k);
        let proof = approval_verify(&owner, &k, "transcript").unwrap();
        assert!(!owner.admit_effect("s", "run", "call", "Read", &serde_json::json!({})));
        assert_eq!(proof["tool"]["arguments"], "one write");
        assert!(approval_verify(&owner, &k, "transcript").is_err());
        tool(&owner, &k, ToolEvidence::Started).unwrap();
        approval_wait(&owner, &k, 0).unwrap();
    }
    assert_eq!(approval_resolve(&owner, &k).unwrap().phase, Phase::Running);
    assert!(approval_resolve(&owner, &k).is_err());
    tool(&owner, &k, ToolEvidence::Completed).unwrap();
    checkpoint(&owner, &k, Phase::Finished).unwrap();
    let db = owner.db.lock().unwrap();
    for (query, count) in [
        ("SELECT count(*) FROM approval_points", 0),
        ("SELECT count(*) FROM turn_points", 0),
        ("SELECT count(*) FROM evidence WHERE state='completed'", 1),
        (
            "SELECT count(*) FROM evidence WHERE state='not_executed'",
            2,
        ),
    ] {
        assert_eq!(
            db.query_row(query, [], |r| r.get::<_, i64>(0)).unwrap(),
            count
        );
    }
}

#[test]
fn waiting_for_approval_is_not_a_write_but_grant_rechecks_other_writes() {
    let dir = tempfile::tempdir().unwrap();
    let owner = Journal::open(dir.path()).unwrap();
    let pending = approval_setup(&owner);
    let other = queue(&owner, "peer", "write", "ws");
    checkpoint(&owner, &other, Phase::Running).unwrap();
    tool(&owner, &other, ToolEvidence::Started).unwrap();
    tool(&owner, &other, ToolEvidence::Unknown).unwrap();
    assert_eq!(approval_resolve(&owner, &pending), Err(Error::UnsafeResume));
    assert!(!owner.admit_effect("s", "run", "call", "tool", &serde_json::json!({})));
    let next = Journal::open(dir.path()).unwrap();
    assert!(next.candidates().unwrap().is_empty());
    let view = quarantine(dir.path(), "ws", None).unwrap();
    assert_eq!(view["paused"][0]["session"], "s");
    assert_eq!(view["pending"][0]["session"], "peer");
    assert_eq!(next.recovery_status().unwrap()["unresolved_tools"], 1);
}

#[test]
fn concurrent_approval_and_switch_have_one_winner() {
    for _ in 0..8 {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::open(dir.path()).unwrap();
        let k = approval_setup(&j);
        start_switch(&j);
        std::thread::scope(|scope| {
            let reply = scope.spawn(|| approval_resolve(&j, &k).unwrap().phase);
            let detached = j.commit_handoff(&["s".to_owned()], &[4; 32], || true);
            let received = reply.join().unwrap();
            assert_eq!(
                received,
                if detached {
                    Phase::Queued
                } else {
                    Phase::Running
                }
            );
            if !detached {
                tool(&j, &k, ToolEvidence::NotExecuted).unwrap();
                checkpoint(&j, &k, Phase::Finished).unwrap();
            }
            let replacement = Journal::open(dir.path()).unwrap();
            assert_eq!(replacement.candidates().unwrap().is_empty(), !detached);
        });
    }
}

#[test]
fn approval_rejects_changed_proof_or_history_and_uncommitted_crash() {
    for case in ["proof", "transcript", "crash"] {
        let dir = tempfile::tempdir().unwrap();
        let owner = Journal::open(dir.path()).unwrap();
        let k = approval_setup(&owner);
        start_switch(&owner);
        if case == "crash" {
            let next = Journal::open(dir.path()).unwrap();
            assert!(next.candidates().unwrap().is_empty());
            assert_eq!(next.recovery_status().unwrap()["needs_review"], 1);
            assert_eq!(next.recovery_status().unwrap()["paused"], 1);
            queue(&next, "peer", "fresh", "ws");
            continue;
        }
        assert!(owner.commit_handoff(&["s".into()], &[2; 32], || true));
        let next = Journal::open(dir.path()).unwrap();
        let key = approval_claim(&next, &k);
        if case == "proof" {
            next.db
                .lock()
                .unwrap()
                .execute("UPDATE approval_points SET proof=?", [b"{}".as_slice()])
                .unwrap();
        }
        assert!(
            approval_verify(
                &next,
                &key,
                if case == "proof" {
                    "transcript"
                } else {
                    "changed"
                }
            )
            .is_err()
        );
        assert_eq!(
            checkpoint(&next, &key, Phase::Finished).unwrap().phase,
            Phase::NeedsReview
        );
        assert!(tool(&next, &key, ToolEvidence::Started).is_err());
    }
}

#[test]
fn incomplete_or_multiple_pending_calls_block_transfer_without_interrupting_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::open(dir.path()).unwrap();
    let k = queue(&j, "s", "sub", "ws");
    checkpoint(&j, &k, Phase::Running).unwrap();
    assert!(approval_wait(&j, &k, 0).is_err());
    tool(&j, &k, ToolEvidence::Started).unwrap();
    j.apply(Op::Reconcile {
        key: k.clone(),
        run_id: "run".into(),
        call_id: "extra".into(),
        evidence: ToolEvidence::Started,
    })
    .unwrap();
    assert!(approval_wait(&j, &k, 0).is_err());
    start_switch(&j);
    assert!(!j.commit_handoff(&["s".into()], &[3; 32], || true));
    tool(&j, &k, ToolEvidence::Completed).unwrap();
    j.apply(Op::Reconcile {
        key: k.clone(),
        run_id: "run".into(),
        call_id: "extra".into(),
        evidence: ToolEvidence::Completed,
    })
    .unwrap();
    checkpoint(&j, &k, Phase::Finished).unwrap();
}
