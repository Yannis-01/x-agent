use super::*;
use codeagent_plugin_agent_runtime::v1::application::AppPlugin;
use cordis_rs::{PreparedPlugin, Runtime};

#[tokio::test]
async fn retiring_managed_app_keeps_business_operations_closed() {
    let mut state = ServerState::default();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let other = Arc::new(Mutex::new(AppState::default()));
    let wrong = ctx
        .spawn(PreparedPlugin::prepare(AppPlugin::new(), other).unwrap())
        .await
        .unwrap();
    let service = ctx
        .get::<AppService>()
        .unwrap()
        .trace(ctx.clone())
        .original()
        .clone();
    assert!(state.bind_app(service).is_err());
    wrong.dispose().await.unwrap();

    let mounted = ctx
        .spawn(PreparedPlugin::prepare(AppPlugin::new(), state.app.clone()).unwrap())
        .await
        .unwrap();
    state
        .bind_app(
            ctx.get::<codeagent_plugin_agent_runtime::v1::application::AppService>()
                .unwrap()
                .trace(ctx.clone())
                .original()
                .clone(),
        )
        .unwrap();
    assert_eq!(state.lock_app().unwrap().session_count(), 0);
    let held = state.lock_app().unwrap();
    assert!(matches!(state.try_lock_app(), Err(AppAccessError::Busy)));
    drop(held);

    mounted.dispose().await.unwrap();
    assert!(matches!(state.lock_app(), Err(AppAccessError::Unavailable)));
    assert!(matches!(
        state.try_lock_app(),
        Err(AppAccessError::Unavailable),
    ));
}
