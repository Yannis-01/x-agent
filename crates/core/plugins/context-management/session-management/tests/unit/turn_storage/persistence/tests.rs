//! 契约迁移映射、接纳计划和后端错误归类的纯逻辑测试。

use crate::storage::StorageError;
use crate::turn_storage::{
    admission_plan, admission_version, backend_storage_error, durable_write,
};
use agent_runtime_contracts::{
    AdmissionModel, TurnAdmissionRequest, TurnAdmissionScope, TurnSnapshot, TurnTransition,
};
use core_contracts::{
    IdempotencyKey, ModelRef, RequestId, SessionId, SubmitTurn, TextProviderIdentity, TurnId,
    TurnLifecycleError, TurnLifecycleErrorKind, TurnState,
};
use std::borrow::Cow;

fn snapshot(turn_id: &str, state: TurnState, version: i64) -> TurnSnapshot {
    TurnSnapshot {
        turn_id: TurnId::from(turn_id),
        session_id: SessionId::from("session"),
        state,
        state_version: version,
    }
}

#[test]
fn durable_write_copies_turn_and_both_versions() {
    let transition = TurnTransition {
        before: snapshot("turn", TurnState::Running, 2),
        after: snapshot("turn", TurnState::Completed, 3),
    };

    let write = durable_write(&transition);

    assert_eq!(write.turn_id, "turn");
    assert_eq!(write.session_id, "session");
    assert_eq!(write.before.state, TurnState::Running);
    assert_eq!(write.before.version, 2);
    assert_eq!(write.after.state, TurnState::Completed);
    assert_eq!(write.after.version, 3);
}

#[test]
fn admission_version_uses_turn_state_and_version() {
    let version = admission_version(&snapshot("turn", TurnState::Admitted, 4));

    assert_eq!(version.state, TurnState::Admitted);
    assert_eq!(version.version, 4);
}

#[test]
fn admission_plan_copies_promotion_provider_model_and_scope() {
    let submission = SubmitTurn::new(
        RequestId::from("request"),
        IdempotencyKey::from("idempotency"),
        SessionId::from("session"),
        "hello".into(),
    );
    let turn = snapshot("turn", TurnState::Admitted, 1);
    let promotion = TurnTransition {
        before: snapshot("next", TurnState::Admitted, 1),
        after: snapshot("next", TurnState::Running, 2),
    };
    let identity = TextProviderIdentity {
        plugin_id: Cow::Borrowed("provider"),
        plugin_version: Cow::Borrowed("1"),
        config_digest: [7; 32],
    };
    let selected = ModelRef {
        provider_id: Some("provider".into()),
        model_id: "model".into(),
    };

    let plan = admission_plan(
        TurnAdmissionRequest {
            scope: TurnAdmissionScope::Launcher,
            branch_id: "branch",
            submission: &submission,
        },
        &turn,
        Some(&promotion),
        Some(&identity),
        Some(AdmissionModel {
            selected: &selected,
            expected: None,
            expected_revision: None,
        }),
        Some("credentials"),
    );

    assert_eq!(plan.turn_id, "turn");
    assert_eq!(plan.version.state, TurnState::Admitted);
    assert_eq!(plan.version.version, 1);
    let promotion = plan.promotion.unwrap();
    assert_eq!(promotion.turn_id, "next");
    assert_eq!(promotion.session_id, "session");
    assert_eq!(promotion.before.state, TurnState::Admitted);
    assert_eq!(promotion.after.state, TurnState::Running);
    let provider = plan.provider.unwrap();
    assert_eq!(provider.plugin_id, "provider");
    assert_eq!(provider.plugin_version, "1");
    assert_eq!(provider.config_digest, [7; 32]);
    assert_eq!(plan.model.unwrap().selected.model_id, "model");
    assert_eq!(plan.model_credential_scope, Some("credentials"));
}

#[test]
fn backend_storage_error_keeps_sqlite_diagnostics_and_stable_categories() {
    let original = StorageError::QueueFull;
    let error = TurnLifecycleError::with_source(TurnLifecycleErrorKind::Unavailable, original);
    assert!(matches!(
        backend_storage_error(error),
        StorageError::QueueFull
    ));

    let error = TurnLifecycleError::new(TurnLifecycleErrorKind::StateConflict);
    assert!(matches!(
        backend_storage_error(error),
        StorageError::TurnConflict
    ));
    let error = TurnLifecycleError::new(TurnLifecycleErrorKind::Unavailable);
    assert!(matches!(
        backend_storage_error(error),
        StorageError::Recovery(_)
    ));
}
