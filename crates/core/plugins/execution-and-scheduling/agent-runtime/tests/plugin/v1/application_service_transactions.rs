use agent_runtime_contracts::application::AppError;
use agent_runtime_contracts::services::AppService;
use codeagent_plugin_agent_runtime::v1::application::{AppPlugin, AppState};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::{IdempotencyKey, RequestId, SessionId, SubmitTurn};
use std::sync::{Arc, Mutex};

#[derive(Debug, PartialEq)]
enum PersistenceFailure {
    Rejected,
    Application(AppError),
}
impl From<AppError> for PersistenceFailure {
    fn from(error: AppError) -> Self {
        Self::Application(error)
    }
}

#[tokio::test]
async fn public_guard_preserves_transaction_rollback_and_original_callback_errors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(
            PreparedPlugin::prepare(AppPlugin::new(), Arc::new(Mutex::new(AppState::default())))
                .unwrap(),
        )
        .await
        .unwrap();
    let service = ctx.get::<AppService>().unwrap();
    let session = SessionId::from("contract-transaction");
    let input = SubmitTurn::new(
        RequestId::from("r"),
        IdempotencyKey::from("i"),
        session.clone(),
        "input".to_owned(),
    );
    service
        .call(|service, _| {
            let mut app = service.lock().unwrap();
            app.create_session(session.clone());
            let result = app.submit_turn_planned_with(input.clone(), |_, _, _| {
                Err::<(), _>(PersistenceFailure::Rejected)
            });
            assert_eq!(result, Err(PersistenceFailure::Rejected));
            assert!(app.session(&session).unwrap().active_turn().is_none());
            assert_eq!(app.session(&session).unwrap().queued_len(), 0);
            let mut commits = 0;
            let receipt = app
                .submit_turn_planned_with(input.clone(), |_, _, _| {
                    commits += 1;
                    Ok::<_, PersistenceFailure>(())
                })
                .unwrap();
            assert_eq!(commits, 1);
            let replay = app
                .submit_turn_planned_with::<PersistenceFailure>(input, |_, _, _| {
                    panic!("replay must not persist again")
                })
                .unwrap();
            assert_eq!(receipt, replay);
            let before = app.turn(&receipt.turn_id).unwrap();
            let cancelled = app.cancel_turn_with(&receipt.turn_id, before.state_version, |_, _| {
                Err::<(), _>(PersistenceFailure::Rejected)
            });
            assert_eq!(cancelled, Err(PersistenceFailure::Rejected));
            assert_eq!(app.turn(&receipt.turn_id), Some(before));
            drop(app);
        })
        .unwrap();
    fiber.dispose().await.unwrap();
}
