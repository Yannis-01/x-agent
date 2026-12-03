use codeagent_plugin_agent_runtime::v1::application::{
    AppAccessError, AppPlugin, AppService, AppState,
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{FiberState, PreparedPlugin, Runtime};
use core_contracts::SessionId;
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
    let service = ctx
        .reflect()
        .get::<AppService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(service.owns_state(&state));
    let held = state.lock().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let checked_service = service.clone();
    let checked_state = state.clone();
    let checking = std::thread::spawn(move || {
        send.send(checked_service.owns_state(&checked_state))
            .unwrap()
    });
    let result = receive.recv_timeout(std::time::Duration::from_secs(1));
    drop(held);
    checking.join().unwrap();
    assert_eq!(
        result,
        Ok(true),
        "source identity must remain available while the state is locked"
    );

    assert!(service.lock().unwrap().create_session(session.clone()));
    assert!(state.lock().unwrap().session(&session).is_some());

    fiber.dispose().await.unwrap();
    assert!(ctx.get::<AppService>().is_err());
    assert!(!service.is_active());
    assert!(matches!(service.lock(), Err(AppAccessError::Unavailable)));
}
