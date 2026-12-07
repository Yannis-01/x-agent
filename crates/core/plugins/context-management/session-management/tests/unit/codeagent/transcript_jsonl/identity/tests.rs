use super::*;
use serde_json::json;

fn identity_state() -> IdentityState {
    IdentityState::default()
}

#[test]
fn missing_uuid_is_generated() {
    let mut state = identity_state();
    let outcome = assign_identity(
        &mut state,
        json!({"type": "user", "timestamp": "2026-01-01T00:00:00Z"}),
        "generated".to_owned(),
        "fallback",
    )
    .unwrap();
    match outcome {
        IdentityOutcome::Write(entry) => assert_eq!(entry["uuid"], "generated"),
        IdentityOutcome::Duplicate(revision) => panic!("unexpected duplicate {revision}"),
    }
}

#[test]
fn explicit_uuid_is_kept() {
    let mut state = identity_state();
    let outcome = assign_identity(
        &mut state,
        json!({"type": "user", "uuid": "kept", "timestamp": "2026-01-01T00:00:00Z"}),
        "generated".to_owned(),
        "fallback",
    )
    .unwrap();
    match outcome {
        IdentityOutcome::Write(entry) => assert_eq!(entry["uuid"], "kept"),
        IdentityOutcome::Duplicate(revision) => panic!("unexpected duplicate {revision}"),
    }
}

#[test]
fn duplicate_uuid_returns_the_original_revision() {
    let mut state = IdentityState {
        recorded: [("dup".to_owned(), 7u64)].into_iter().collect(),
    };
    let outcome = assign_identity(
        &mut state,
        json!({"type": "user", "uuid": "dup", "timestamp": "2026-01-01T00:00:00Z"}),
        "generated".to_owned(),
        "fallback",
    )
    .unwrap();
    assert_eq!(outcome, IdentityOutcome::Duplicate(7));
}

#[test]
fn missing_timestamp_uses_the_fallback() {
    let mut state = identity_state();
    let outcome = assign_identity(
        &mut state,
        json!({"type": "user"}),
        "generated".to_owned(),
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
    match outcome {
        IdentityOutcome::Write(entry) => assert_eq!(entry["timestamp"], "2026-01-01T00:00:00Z"),
        IdentityOutcome::Duplicate(revision) => panic!("unexpected duplicate {revision}"),
    }
}

#[test]
fn non_object_entry_is_rejected() {
    let mut state = identity_state();
    assert!(assign_identity(&mut state, json!(["nope"]), "u".to_owned(), "ts").is_err());
}

#[test]
fn state_is_rebuilt_from_records_with_first_revision_winning() {
    let records = vec![
        EntryRecord {
            revision: 3,
            entry: json!({"uuid": "a"}),
            operation_id: None,
            created_at: 0,
        },
        EntryRecord {
            revision: 5,
            entry: json!({"uuid": "a"}),
            operation_id: None,
            created_at: 0,
        },
        EntryRecord {
            revision: 6,
            entry: json!({"uuid": "b"}),
            operation_id: None,
            created_at: 0,
        },
    ];
    let state = identity_state_from_records(&records);
    assert_eq!(state.recorded.get("a"), Some(&3));
    assert_eq!(state.recorded.get("b"), Some(&6));
}
