use authorization_and_approval_contracts::StoredApprovalCheckpoint;
use codeagent_plugin_authorization_and_approval::plugin::approval::expiry::observe_checkpoint;
use std::time::{Duration, Instant};

fn checkpoint(sealed_json: &str) -> StoredApprovalCheckpoint {
    StoredApprovalCheckpoint {
        checkpoint_id: "checkpoint".into(),
        turn_id: "turn".into(),
        session_id: "session".into(),
        workspace_id: "workspace".into(),
        owner_id: "owner".into(),
        waiting_version: 2,
        sealed_json: sealed_json.into(),
    }
}

#[test]
fn only_an_unchanged_due_checkpoint_can_skip_verification() {
    let due = Instant::now();
    let cached = observe_checkpoint::<()>(
        Some(checkpoint("original")),
        None,
        |_| Ok(Some(due)),
        |_| panic!("first observation should cache the deadline"),
    )
    .unwrap()
    .unwrap();
    let later = due + Duration::from_secs(60);
    let refreshed = observe_checkpoint::<()>(
        Some(checkpoint("replacement")),
        Some(cached),
        |_| Ok(Some(later)),
        |_| panic!("replacement is still waiting"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(refreshed.deadline, later);
    assert_ne!(refreshed.fingerprint, cached.fingerprint);

    assert!(
        observe_checkpoint::<()>(
            Some(checkpoint("original")),
            Some(cached),
            |_| panic!("unchanged due checkpoint was already verified"),
            |record| {
                assert!(record == &checkpoint("original"));
                Ok(())
            }
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn only_a_successfully_verified_expired_checkpoint_is_suspended() {
    assert!(
        observe_checkpoint::<()>(
            None,
            None,
            |_| panic!("checkpoint missing"),
            |_| panic!("checkpoint missing")
        )
        .unwrap()
        .is_none()
    );
    assert!(matches!(
        observe_checkpoint(
            Some(checkpoint("invalid")),
            None,
            |_| Err("invalid seal"),
            |_| panic!("verification failed")
        ),
        Err("invalid seal")
    ));
    assert!(matches!(
        observe_checkpoint(
            Some(checkpoint("expired")),
            None,
            |_| Ok(None),
            |record| {
                assert!(record == &checkpoint("expired"));
                Err("checkpoint changed before suspension")
            }
        ),
        Err("checkpoint changed before suspension")
    ));
}
