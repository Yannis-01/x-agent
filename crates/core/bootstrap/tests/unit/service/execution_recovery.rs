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
