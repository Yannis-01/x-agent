//! 验证 Cordis 挂载、服务退役和旧令牌失效。
mod support;

use codeagent_plugin_session_state::SessionStatePlugin;
use cordis_plugin_sdk::{Runtime, ServiceVisibility, sdk::PropertyContextExt};
use session_state_contracts::{SessionStateService, StateError};
use support::{claim, command, prompt};
use tokio::runtime::Handle;

/// 即使没有 Runtime 实例，挂载也提供队列，退役立即取消运行命令。
#[tokio::test]
async fn mounting_and_retirement_are_generation_scoped() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let published = || {
        context
            .reflect()
            .get::<SessionStateService>(ServiceVisibility::Published)
            .unwrap()
    };
    let fiber = SessionStatePlugin.activate(&context).await.unwrap();
    fiber.ready().await.unwrap();
    let old = published().unwrap();
    old.api.enqueue(command()).unwrap();
    let stale = old.api.acquire(claim("C")).unwrap().pop().unwrap();
    fiber.dispose().await.unwrap();
    assert!(stale.cancellation_token.is_cancelled());
    assert!(published().is_none());
    assert_eq!(old.api.enqueue(prompt("P")), Err(StateError::Closing));
    let next = SessionStatePlugin.activate(&context).await.unwrap();
    next.ready().await.unwrap();
    let new = published().unwrap();
    new.api.enqueue(command()).unwrap();
    let current = new.api.acquire(claim("C")).unwrap().pop().unwrap();
    let stale = new.api.release(stale.work_token).unwrap_err();
    assert_eq!(stale.error, StateError::StaleToken);
    old.api.release(stale.token).unwrap();
    assert!(!current.cancellation_token.is_cancelled());
    new.api.release(current.work_token).unwrap();
    next.dispose().await.unwrap();
}
