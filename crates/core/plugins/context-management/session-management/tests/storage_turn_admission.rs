use agent_runtime_contracts::{
    AdmissionModel, AdmissionProvider, AdmissionVersion, TurnAdmissionError, TurnAdmissionPlan,
    TurnAdmissionRequest, TurnAdmissionScope, TurnAdmissionStore, TurnAdmissionWrite,
};
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use core_contracts::{SubmitTurn, TurnState, model::ModelRef};

fn submission(session: &str, request: &str, key: &str) -> SubmitTurn {
    let mut value = SubmitTurn::new(request.into(), key.into(), session.into(), "hello".into());
    value.client_capabilities = vec!["event.delta".into()];
    value
}

#[test]
fn lazy_default_is_idempotent_and_cannot_replace_a_manual_switch() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("db.sqlite")).unwrap();
    store.create_legacy_local_session("old").unwrap();
    let scope = TurnAdmissionScope::Launcher;
    let default = ModelRef {
        provider_id: Some("p".into()),
        model_id: "one".into(),
    };
    let other = ModelRef {
        provider_id: Some("p".into()),
        model_id: "two".into(),
    };
    let first = store
        .initialize_missing_selection("old", scope, &default)
        .unwrap();
    assert_eq!(first.revision, 1);
    assert_eq!(first.model, default);
    store
        .write_session_model_selection("old", scope, &other)
        .unwrap();
    let saved = store
        .initialize_missing_selection("old", scope, &default)
        .unwrap();
    assert_eq!(saved.model, other);
    assert_eq!(saved.revision, 2);
    assert!(
        store
            .initialize_missing_selection("missing", scope, &default)
            .is_err()
    );
    assert!(
        store
            .initialize_missing_selection("old", TurnAdmissionScope::Owner("stranger"), &default)
            .is_err()
    );
}

#[test]
fn failed_model_switch_history_rolls_back_selection_and_event() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("turn.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let original = ModelRef {
        provider_id: Some("provider".into()),
        model_id: "original".into(),
    };
    store
        .create_local_session_with_model("session", Some(&original))
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_switch_history BEFORE INSERT ON session_model_switch_history
         BEGIN SELECT RAISE(ABORT, 'fixture rejected switch history'); END;",
    )
    .unwrap();
    let replacement = ModelRef {
        provider_id: Some("provider".into()),
        model_id: "replacement".into(),
    };
    let scope = TurnAdmissionScope::Owner("local-user");
    assert!(matches!(
        store.write_session_model_selection("session", scope, &replacement),
        Err(StorageError::Conflict(message)) if message.contains("fixture rejected switch history")
    ));
    assert_eq!(
        store
            .read_session_model_selection("session", scope)
            .unwrap(),
        Some(original)
    );
    let (revision, switches): (i64, i64) = db
        .query_row(
            "SELECT json_extract(metadata_json, '$.model_selection.revision'),
                    (SELECT count(*) FROM events WHERE event_type = 'ModelSwitched')
             FROM sessions WHERE session_id = 'session'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((revision, switches), (1, 0));
}

#[test]
fn typed_admission_uses_the_original_receipt_and_scope_before_lookup() {
    let store = SqliteStore::open_in_memory().unwrap();
    let admission: &dyn TurnAdmissionStore = &store;
    store.create_legacy_local_session("session").unwrap();
    let submission = submission("session", "request-7", "replay-7");
    let request = TurnAdmissionRequest {
        scope: TurnAdmissionScope::Owner("local-user"),
        branch_id: "branch-session",
        submission: &submission,
    };
    let plan = TurnAdmissionPlan {
        request,
        turn_id: "turn-7",
        version: AdmissionVersion {
            state: TurnState::Running,
            version: 2,
        },
        promotion: None,
        model_credential_scope: None,
        provider: Some(AdmissionProvider {
            plugin_id: "example.provider",
            plugin_version: "1.0.0",
            config_digest: [42; 32],
        }),
        model: None,
    };
    assert!(admission.inspect_admission(request).unwrap().is_none());
    let TurnAdmissionWrite::Committed {
        receipt,
        snapshot_error: None,
    } = admission.commit_admission(plan).unwrap()
    else {
        panic!("the first request must commit one Turn");
    };
    let bound = store
        .load_turn_provider_config("turn-7", "session", 2)
        .unwrap()
        .unwrap();
    assert_eq!(bound.config_digest, "2a".repeat(32));
    assert!(bound.model.is_none());

    // 请求已提交后与其并发到达的同参计划应读取原回执，即使生成了另一个 Turn ID。
    let alternate = TurnAdmissionPlan {
        request,
        turn_id: "discarded",
        version: receipt.version,
        promotion: None,
        model_credential_scope: None,
        provider: None,
        model: None,
    };
    assert!(matches!(
        admission.commit_admission(alternate).unwrap(),
        TurnAdmissionWrite::Replayed(replay) if replay == receipt
    ));
    assert_eq!(admission.inspect_admission(request).unwrap(), Some(receipt));

    let wrong_scope = TurnAdmissionRequest {
        scope: TurnAdmissionScope::Owner("other-user"),
        ..request
    };
    assert!(matches!(
        admission.inspect_admission(wrong_scope),
        Err(TurnAdmissionError::SessionNotFound)
    ));
    assert!(matches!(
        admission.commit_admission(TurnAdmissionPlan {
            request: wrong_scope,
            turn_id: "discarded-other",
            version: AdmissionVersion {
                state: TurnState::Admitted,
                version: 1,
            },
            promotion: None,
            model_credential_scope: None,
            provider: None,
            model: None,
        }),
        Err(TurnAdmissionError::SessionNotFound)
    ));
    assert!(store.load_turn("discarded").unwrap().is_none());
    assert!(store.load_turn("discarded-other").unwrap().is_none());
}

#[test]
fn switching_selection_preserves_pinned_model_and_rejects_stale_admission() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store.create_legacy_local_session("session").unwrap();
    store.create_legacy_local_session("other").unwrap();
    let owner = TurnAdmissionScope::Owner("local-user");
    let initial = ModelRef {
        provider_id: Some("first".into()),
        model_id: "model-a".into(),
    };
    let target = ModelRef {
        provider_id: Some("second".into()),
        model_id: "model-b".into(),
    };
    let provider = Some(AdmissionProvider {
        plugin_id: "example.provider",
        plugin_version: "1.0.0",
        config_digest: [42; 32],
    });
    let first = submission("session", "first", "key-first");
    let first_plan = || TurnAdmissionPlan {
        request: TurnAdmissionRequest {
            scope: owner,
            branch_id: "branch-session",
            submission: &first,
        },
        turn_id: "turn-first",
        version: AdmissionVersion {
            state: TurnState::Running,
            version: 2,
        },
        promotion: None,
        model_credential_scope: None,
        provider,
        model: Some(AdmissionModel {
            selected: &initial,
            expected: None,
            expected_revision: None,
        }),
    };
    assert!(matches!(
        store.commit_admission(first_plan()).unwrap(),
        TurnAdmissionWrite::Committed { .. }
    ));
    assert!(matches!(
        store.write_session_model_selection(
            "session",
            TurnAdmissionScope::Owner("other-user"),
            &target
        ),
        Err(StorageError::NotFound(_))
    ));
    store
        .write_session_model_selection("session", owner, &target)
        .unwrap();

    let second = submission("session", "second", "key-second");
    let stale_plan = TurnAdmissionPlan {
        request: TurnAdmissionRequest {
            submission: &second,
            ..first_plan().request
        },
        turn_id: "turn-second",
        version: AdmissionVersion {
            state: TurnState::Admitted,
            version: 1,
        },
        ..first_plan()
    };
    assert!(matches!(
        store.commit_admission(stale_plan),
        Err(TurnAdmissionError::Conflict)
    ));
    assert!(store.load_turn("turn-second").unwrap().is_none());
    // A -> B -> A 后模型值相同，旧的选择修订号仍不能接纳 Turn。
    store
        .write_session_model_selection("session", owner, &initial)
        .unwrap();
    store
        .write_session_model_selection("session", owner, &target)
        .unwrap();
    assert!(matches!(
        store.commit_admission(TurnAdmissionPlan {
            request: TurnAdmissionRequest {
                submission: &second,
                ..first_plan().request
            },
            turn_id: "turn-second",
            version: AdmissionVersion {
                state: TurnState::Admitted,
                version: 1
            },
            model: Some(AdmissionModel {
                selected: &target,
                expected: Some(&target),
                expected_revision: Some(1),
            }),
            ..first_plan()
        }),
        Err(TurnAdmissionError::Conflict)
    ));
    assert!(store.load_turn("turn-second").unwrap().is_none());
    assert!(matches!(
        store.commit_admission(first_plan()).unwrap(),
        TurnAdmissionWrite::Replayed(_)
    ));
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store
            .read_session_model_selection("session", owner)
            .unwrap(),
        Some(target)
    );
    assert_eq!(
        store.read_session_model_selection("other", owner).unwrap(),
        None
    );
    let bound = store
        .load_turn_provider_config("turn-first", "session", 2)
        .unwrap()
        .unwrap();
    assert_eq!(bound.model, Some(initial));
}

#[test]
fn a_single_turn_override_replays_after_restart_and_never_changes_session_selection() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let scope = TurnAdmissionScope::Owner("local-user");
    store.create_legacy_local_session("session").unwrap();
    let session_model = ModelRef {
        provider_id: Some("session-provider".into()),
        model_id: "base".into(),
    };
    let override_model = ModelRef {
        provider_id: Some("override-provider".into()),
        model_id: "vendor/chat".into(),
    };
    store
        .write_session_model_selection("session", scope, &session_model)
        .unwrap();

    let mut submission = submission("session", "override-request", "override-key");
    submission.model = Some(override_model.clone());
    let request = TurnAdmissionRequest {
        scope,
        branch_id: "branch-session",
        submission: &submission,
    };
    let TurnAdmissionWrite::Committed { receipt, .. } = store
        .commit_admission(TurnAdmissionPlan {
            request,
            turn_id: "overridden-turn",
            version: AdmissionVersion {
                state: TurnState::Running,
                version: 2,
            },
            promotion: None,
            model_credential_scope: None,
            provider: Some(AdmissionProvider {
                plugin_id: "example.provider",
                plugin_version: "1.0.0",
                config_digest: [17; 32],
            }),
            model: Some(AdmissionModel {
                selected: &override_model,
                expected: None,
                expected_revision: None,
            }),
        })
        .unwrap()
    else {
        panic!("a fresh override must commit");
    };
    drop(store);

    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(reopened.inspect_admission(request).unwrap(), Some(receipt));
    assert_eq!(
        reopened
            .read_session_model_selection("session", scope)
            .unwrap(),
        Some(session_model.clone())
    );
    assert_eq!(
        reopened
            .load_turn_provider_config("overridden-turn", "session", 2)
            .unwrap()
            .unwrap()
            .model,
        Some(override_model)
    );
    for model in [None, Some(session_model)] {
        let mut modified = submission.clone();
        modified.model = model;
        assert!(matches!(
            reopened.inspect_admission(TurnAdmissionRequest {
                submission: &modified,
                ..request
            }),
            Err(TurnAdmissionError::IdempotencyConflict)
        ));
    }
    let accepted = reopened
        .read_events("session", 0, 20)
        .unwrap()
        .into_iter()
        .find(|event| event.event_type == "TurnAccepted")
        .unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(accepted.payload_json.as_deref().unwrap()).unwrap();
    assert_eq!(payload["model_binding"]["source"], "sdk_override");
    assert_eq!(
        payload["model_binding"]["selected"]["model_id"],
        "vendor/chat"
    );
}
