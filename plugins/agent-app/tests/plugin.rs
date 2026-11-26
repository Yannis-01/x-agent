use agent_app::{AppAccessError, AppPlugin, AppService, AppState};
use agent_contracts::SessionId;
use cordis_kernel::{FiberState, PreparedPlugin, Runtime};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn serves_the_original_coordinator_and_retires_old_handles() {
    let state = Arc::new(Mutex::new(AppState::default()));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = PreparedPlugin::prepare(AppPlugin::new(), state.clone()).unwrap();
    let fiber = ctx.spawn(plugin).await.unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);

    let session = SessionId::from("shared-coordinator-state");
    let service = ctx.try_service::<AppService>().unwrap();
    assert!(service.owns_state(&state));
    assert!(service.lock().unwrap().create_session(session.clone()));
    assert!(state.lock().unwrap().session(&session).is_some());

    fiber.dispose().await.unwrap();
    assert!(ctx.try_service::<AppService>().is_err());
    assert!(!service.is_active());
    assert!(matches!(service.lock(), Err(AppAccessError::Unavailable)));
}
