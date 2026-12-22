//! 验证 Cordis 挂载、服务退役和旧令牌失效。
mod support;

use codeagent_plugin_session_state::SessionStatePlugin;
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::SessionCreatedEvent;
use context_management_contracts::session::session::SessionCreatedPayload;
use cordis_plugin_sdk::{
    CallbackError, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Runtime,
    ServiceVisibility, sdk::PropertyContextExt,
};
use core_contracts::SessionId;
use session_state_contracts::{
    SessionStateService, StateError, WorkCancelAction, WorkCancelDecision, WorkCancelRequest,
    WorkCancelWaterfall,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use support::{claim, command, prompt};
use tokio::runtime::Handle;

/// 以全局 Waterfall 监听器模拟 Runtime 侧的撤销处理。
struct CancelListener(Arc<dyn Fn(WorkCancelRequest) -> WorkCancelDecision + Send + Sync>);

impl Plugin for CancelListener {
    type Config = Arc<dyn Fn(WorkCancelRequest) -> WorkCancelDecision + Send + Sync>;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session_state.cancel_listener"
    }

    fn prepare(&self, _: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(self.0.clone())
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, decide: &Self::Input) -> std::io::Result<()> {
        let decide = Arc::clone(decide);
        ctx.on(
            Listener::<WorkCancelWaterfall>::around(move |_, request, _next| {
                let decision = decide(request);
                Box::pin(async move { Ok::<_, CallbackError>(decision) })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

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

/// 新建会话事件会在没有任何 Prompt 时登记可查询的 Idle 状态。
#[tokio::test]
async fn session_created_event_registers_idle_session() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = SessionStatePlugin.activate(&context).await.unwrap();
    fiber.ready().await.unwrap();
    let service = context
        .reflect()
        .get::<SessionStateService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();

    context
        .emit::<SessionCreatedEvent>(
            EventEnvelope::new(
                "00000000-0000-7000-8000-000000000000",
                SessionCreatedEvent::NAME,
                "1970-01-01T00:00:00.000Z",
                SessionCreatedPayload {
                    cwd: std::path::PathBuf::from("."),
                    params: Default::default(),
                    parent_session_id: None,
                    parent_type: Default::default(),
                },
            )
            .with_session_id("session-created"),
        )
        .unwrap();

    assert_eq!(
        service.api.list_sessions().unwrap(),
        vec![SessionId::from("session-created")]
    );
    assert_eq!(
        service
            .api
            .get_status(&SessionId::from("session-created"))
            .unwrap()
            .status,
        session_state_contracts::SessionStatus::Idle
    );
    fiber.dispose().await.unwrap();
}

/// Pending Prompt 由 State 直接删除，并通过 Waterfall 通知 Runtime 结算等待者。
#[tokio::test]
async fn preempt_cancel_removes_pending_prompt_and_dispatches_settlement() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    let captured_config = Arc::clone(&requests);
    context
        .plugin(
            CancelListener(Arc::new(move |request| {
                captured.lock().unwrap().push(request);
                WorkCancelDecision::Settled
            })),
            Arc::new(move |request| {
                captured_config.lock().unwrap().push(request);
                WorkCancelDecision::Settled
            }),
        )
        .await
        .unwrap();
    let fiber = SessionStatePlugin.activate(&context).await.unwrap();
    fiber.ready().await.unwrap();
    let state = context
        .reflect()
        .get::<SessionStateService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let sid = SessionId::from("sid");
    state.api.enqueue(prompt("P")).unwrap();

    let decision = state
        .api
        .preempt_cancel(&sid, &"P".to_owned(), "launcher")
        .await
        .unwrap();

    assert_eq!(decision, WorkCancelDecision::Removed);
    assert!(state.api.list(&sid).unwrap().items.is_empty());
    assert_eq!(
        *requests.lock().unwrap(),
        [WorkCancelRequest {
            session_id: sid,
            work_id: "P".into(),
            principal: "launcher".into(),
            action: WorkCancelAction::SettleRemoved,
        }]
    );
    fiber.dispose().await.unwrap();
}

/// 已领取 Prompt 不能由 State 删除，改由 Waterfall 交给 Runtime 判定本地资源。
#[tokio::test]
async fn preempt_cancel_dispatches_running_prompt_to_runtime() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let count = Arc::new(AtomicUsize::new(0));
    let captured = Arc::clone(&count);
    let captured_config = Arc::clone(&count);
    context
        .plugin(
            CancelListener(Arc::new(move |request| {
                captured.fetch_add(1, Ordering::SeqCst);
                assert_eq!(request.action, WorkCancelAction::CancelUnconfirmed);
                WorkCancelDecision::Consumed
            })),
            Arc::new(move |request| {
                assert_eq!(request.action, WorkCancelAction::CancelUnconfirmed);
                captured_config.fetch_add(1, Ordering::SeqCst);
                WorkCancelDecision::Consumed
            }),
        )
        .await
        .unwrap();
    let fiber = SessionStatePlugin.activate(&context).await.unwrap();
    fiber.ready().await.unwrap();
    let state = context
        .reflect()
        .get::<SessionStateService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let sid = SessionId::from("sid");
    state.api.enqueue(prompt("P")).unwrap();
    let work = state.api.acquire(claim("P")).unwrap().pop().unwrap();

    let decision = state
        .api
        .preempt_cancel(&sid, &work.id, "launcher")
        .await
        .unwrap();

    assert_eq!(decision, WorkCancelDecision::Consumed);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        state.api.list(&sid).unwrap().items[0].status,
        session_state_contracts::WorkStatus::Running
    );
    fiber.dispose().await.unwrap();
}
