//! 模型凭据选版必须与 Turn 接纳和审计共用 SQLite 事务边界。

use agent_runtime_contracts::{TurnProviderVerificationError, TurnProviderVerifier};
use codeagent_plugin_session_management::storage::{
    MessageTurnAdmission, ModelCredentialRotation, SqliteStore, TurnVersion,
};

const SCOPE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LINK: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const NEXT_LINK: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const FIRST: &str = "11111111111111111111111111111111";
const NEXT: &str = "22222222222222222222222222222222";

#[test]
fn rotation_keeps_existing_turn_pins_and_replays_only_an_exact_confirmation() {
    let store = SqliteStore::open_in_memory().unwrap();
    store.create_legacy_local_session("session").unwrap();
    admit(&store, "turn-no-secret");
    assert_eq!(
        store
            .turn_model_credential("turn-no-secret", SCOPE)
            .unwrap(),
        None
    );

    let first = rotate(FIRST, None, LINK);
    store.stage_model_credential(&first).unwrap();
    store.publish_model_credential(&first).unwrap();
    admit(&store, "turn-first");
    let second = rotate(NEXT, Some(FIRST), NEXT_LINK);
    store.stage_model_credential(&second).unwrap();
    store.publish_model_credential(&second).unwrap();
    admit(&store, "turn-next");

    assert_eq!(
        store
            .turn_model_credential("turn-first", SCOPE)
            .unwrap()
            .as_deref(),
        Some(FIRST)
    );
    assert_eq!(
        store
            .turn_model_credential("turn-next", SCOPE)
            .unwrap()
            .as_deref(),
        Some(NEXT)
    );
    store
        .verify_credential_scope("turn-first", Some(SCOPE))
        .unwrap();
    assert!(matches!(
        store.verify_credential_scope("turn-first", None),
        Err(TurnProviderVerificationError::Conflict)
    ));
    assert!(matches!(
        store.verify_credential_scope("turn-first", Some(LINK)),
        Err(TurnProviderVerificationError::Conflict)
    ));
    assert!(store.claim_retired_model_credentials().unwrap().is_empty());
    assert_eq!(
        store
            .model_credential_receipt(SCOPE, LINK, LINK, "operator")
            .unwrap()
            .as_deref(),
        Some(FIRST)
    );
    assert!(
        store
            .model_credential_receipt(SCOPE, LINK, LINK, "other")
            .is_err()
    );
    assert_eq!(
        store.active_model_credential(SCOPE).unwrap().as_deref(),
        Some(NEXT)
    );
}

fn rotate<'a>(
    version: &'a str,
    previous: Option<&'a str>,
    identity: &'a str,
) -> ModelCredentialRotation<'a> {
    ModelCredentialRotation {
        scope: SCOPE,
        version,
        previous,
        request_key: identity,
        confirmation_hash: identity,
        actor: "operator",
    }
}

fn admit(store: &SqliteStore, turn: &str) {
    store
        .admit_scoped_local_turn(
            MessageTurnAdmission {
                turn_id: turn,
                session_id: "session",
                branch_id: "branch-session",
                input_message_id: turn,
                config_snapshot_id: "config-default",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: turn,
                request_id: turn,
                idempotency_key: turn,
                input_reference: turn,
                role: "user",
                content_json: Some("fixture"),
                content_digest: "fixture",
                now: "2026-11-23T00:00:00Z",
            },
            TurnVersion {
                state: "Admitted",
                version: 1,
            },
            "{}",
            None,
            Some(SCOPE),
        )
        .unwrap();
}
