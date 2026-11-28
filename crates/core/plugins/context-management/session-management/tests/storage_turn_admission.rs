use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{
    AdmissionProvider, AdmissionVersion, SubmitTurn, TurnAdmissionError, TurnAdmissionPlan,
    TurnAdmissionRequest, TurnAdmissionScope, TurnAdmissionStore, TurnAdmissionWrite, TurnState,
};

fn submission(session: &str, request: &str, key: &str) -> SubmitTurn {
    let mut value = SubmitTurn::new(request.into(), key.into(), session.into(), "hello".into());
    value.client_capabilities = vec!["event.delta".into()];
    value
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
    };
    assert!(admission.inspect_admission(request).unwrap().is_none());
    let TurnAdmissionWrite::Committed {
        receipt,
        snapshot_error: None,
    } = admission.commit_admission(plan).unwrap()
    else {
        panic!("the first request must commit one Turn");
    };
    assert_eq!(
        store
            .load_turn_provider_config("turn-7", "session", 2)
            .unwrap()
            .unwrap()
            .config_digest,
        "2a".repeat(32)
    );

    // 请求已提交后与其并发到达的同参计划应读取原回执，即使生成了另一个 Turn ID。
    let alternate = TurnAdmissionPlan {
        request,
        turn_id: "discarded",
        version: receipt.version,
        promotion: None,
        model_credential_scope: None,
        provider: None,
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
        }),
        Err(TurnAdmissionError::SessionNotFound)
    ));
    assert!(store.load_turn("discarded").unwrap().is_none());
    assert!(store.load_turn("discarded-other").unwrap().is_none());
}
