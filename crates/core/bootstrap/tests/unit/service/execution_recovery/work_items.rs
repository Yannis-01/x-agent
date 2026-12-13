use super::super::{Key, Op, Phase};
use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionId,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryApi;
use core_runtime_services::recovery::with_work_item_turn;

fn open(dir: &std::path::Path, authorized: Arc<AtomicBool>) -> Journal {
    let journal = Journal::open(dir).unwrap();
    assert!(
        journal
            .work_items
            .guard
            .set(Arc::new(move |session, workspace, digest| {
                workspace == "ws"
                    && session == "dedicated"
                    && matches!(digest, "deviceA" | "deviceB")
                    && authorized.load(Ordering::Acquire)
            }))
            .is_ok()
    );
    journal
}

async fn submit(
    j: &Journal,
    activation: &str,
    digest: &str,
    key: &str,
    submission: &str,
) -> Result<Key, Error> {
    let turn = WorkItemTurn {
        session: "dedicated".into(),
        activation: activation.into(),
        credential_digest: digest.into(),
        request_id: key.into(),
        body_digest: "question".into(),
    };
    with_work_item_turn(Some(turn), async {
        j.admit(
            &RunAgentRequest::new(
                SessionId::from("dedicated"),
                Prompt::text("question"),
                AgentOptions::new("agent".into(), "assistant"),
            ),
            &SubmissionId::new(submission),
            Some("ws"),
            false,
            None,
        )
    })
    .await
}

fn start(j: &Journal, key: Key, run: &str) {
    j.apply(Op::Checkpoint {
        key,
        phase: Phase::Running,
        run_id: Some(run.into()),
    })
    .unwrap();
}

#[tokio::test]
async fn handoff_fences_old_device_queued_input_and_actual_effects_even_when_approval_arrives_late()
{
    let dir = tempfile::tempdir().unwrap();
    let authorized = Arc::new(AtomicBool::new(true));
    let j = open(dir.path(), authorized.clone());
    let a = Actor("deviceA".into());
    let b = Actor("deviceB".into());
    let view = j
        .register_item(&a, "dedicated", "ws", "paired task")
        .unwrap();
    let id = view["id"].as_str().unwrap();
    let activation = view["activation"].as_str().unwrap();
    assert!(j.protects(&SessionId::from("dedicated")).unwrap());
    let other = j
        .transaction(|db| snapshot(db, &grant(db, "dedicated")?.unwrap()))
        .unwrap();
    assert_eq!(other["session_id"], "dedicated");
    assert!(other.get("activation").is_none());
    assert!(j.transfer(&b, id, "unrelated", 1).is_err());
    assert!(
        j.transfer(&Actor("unpaired".into()), id, "dedicated", 1)
            .is_err()
    );
    assert!(
        submit(&j, activation, "deviceB", "k1", "first")
            .await
            .is_err()
    );
    let first = submit(&j, activation, "deviceA", "k1", "first")
        .await
        .unwrap();
    assert!(
        submit(&j, activation, "deviceA", "k1", "duplicate")
            .await
            .is_err()
    );
    assert!(
        j.owned(
            &SessionId::from("dedicated"),
            &SubmissionId::new("duplicate")
        )
        .unwrap()
        .is_none()
    );
    start(&j, first, "run-a");
    assert!(j.admit_effect("dedicated", "run-a", "c1", "read", &json!({"file":"a"})));
    assert!(!j.admit_effect(
        "dedicated",
        "run-a",
        "c1",
        "read",
        &json!({"file":"changed"})
    ));
    let queued = submit(&j, activation, "deviceA", "queued", "queued")
        .await
        .unwrap();
    let winners = std::thread::scope(|s| {
        let workers = (0..16)
            .map(|_| s.spawn(|| j.transfer(&b, id, "dedicated", 1)))
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .filter_map(|w| w.join().unwrap().ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(winners.len(), 1);
    let winner = &winners[0];
    assert_eq!(winner["session_id"], "dedicated");
    assert_eq!(winner["execution"]["submission"], "queued");
    assert!(
        j.apply(Op::Checkpoint {
            key: queued,
            phase: Phase::Running,
            run_id: Some("stale-queued".into()),
        })
        .is_err()
    );
    assert_eq!(winner["revision"], 2);
    assert!(!j.admit_effect("dedicated", "run-a", "late", "write", &json!({})));
    assert!(
        submit(&j, activation, "deviceA", "late", "lost")
            .await
            .is_err()
    );
    let current = winner["activation"].as_str().unwrap();
    assert_ne!(current, activation);
    let second = submit(&j, current, "deviceB", "k2", "second")
        .await
        .unwrap();
    start(&j, second, "run-b");
    assert!(!j.admit_effect("dedicated", "fake", "c2", "read", &json!({})));
    assert!(j.admit_effect("dedicated", "run-b", "c2", "read", &json!({})));
    authorized.store(false, Ordering::Release);
    assert!(!j.admit_effect("dedicated", "run-b", "after-revocation", "read", &json!({})));
    assert!(j.transfer(&a, id, "dedicated", 2).is_err());
    assert!(j.admit_effect("unrelated", "run-a", "c1", "read", &json!({})));
    authorized.store(true, Ordering::Release);
    let restarted = open(dir.path(), authorized);
    assert!(!restarted.admit_effect("dedicated", "run-b", "after-restart", "read", &json!({})));
    assert!(
        submit(&restarted, current, "deviceB", "late", "lost")
            .await
            .is_err()
    );
    let latest = restarted.transfer(&a, id, "dedicated", 2).unwrap();
    assert_eq!(latest["revision"], 3);
    assert_eq!(latest["session_id"], "dedicated");
    assert_eq!(latest["execution"]["run"], "run-b");
}

#[test]
fn fallback_plugin_writes_resolve_the_same_session_as_axum() {
    for path in [
        "/api/v1/session/a-b",
        "/api/v2/session/a-b/abort",
        "/api/v2/session/%61%2Db/prompt_async",
        "/api/v1/session/a-b/revert",
    ] {
        assert_eq!(plugin_session_id(path).as_deref(), Some("a-b"));
    }
    assert_eq!(
        plugin_session_id("/api/v2/session/a%20b+c&d=e/abort").as_deref(),
        Some("a b+c&d=e")
    );
    assert!(plugin_session_id("/api/v2/session").is_none());
    assert!(plugin_session_id("/api/v2/work-items/a-b").is_none());
}
