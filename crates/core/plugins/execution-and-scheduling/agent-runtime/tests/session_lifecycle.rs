//! 在 Session 准备被阻塞时关闭实例或运行时，验证占位能唤醒等待者并防止迟到发布。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentRuntimeService, v2::loop_runtime::DefaultLoopFactory};
use futures_util::poll;
use std::{
    future::{Future, pending},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

mod support;

/// 只挂起第一次查询，使下一代创建请求可以继续。
#[derive(Default)]
struct BlockFirstQuery {
    queried: AtomicBool,
}

impl SessionDelegate for BlockFirstQuery {
    async fn query_session(
        &self,
        input: SessionQueryInput,
    ) -> Result<Option<SessionData>, SessionDelegateError> {
        if !self.queried.swap(true, Ordering::SeqCst) {
            pending::<()>().await;
        }
        Ok(Some(SessionData {
            session_id: input.session_id,
            exists: true,
            in_memory: true,
        }))
    }

    async fn resume_session(
        &self,
        _: SessionResumeInput,
    ) -> Result<SessionData, SessionDelegateError> {
        panic!("an in-memory session is already available")
    }

    async fn create_session(
        &self,
        _: SessionCreateInput,
    ) -> Result<SessionData, SessionDelegateError> {
        panic!("an in-memory session already exists")
    }
}

fn runtime(
    test_context: &support::TestContext,
) -> AgentRuntimeService<DefaultLoopFactory, BlockFirstQuery> {
    AgentRuntimeService::with_delegates(
        test_context.ctx.clone(),
        RuntimeConfig::default(),
        DefaultLoopFactory::default(),
        BlockFirstQuery::default(),
    )
    .unwrap()
}

fn request() -> RunAgentRequest {
    RunAgentRequest::new(
        "s".into(),
        Prompt::text("queued while preparing"),
        AgentOptions::new("a".into(), "assistant"),
    )
}

async fn promptly<T>(operation: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(2), operation)
        .await
        .expect("session preparation must be woken by retirement")
}

/// 在创建者首次 await 处暂停，验证 dispose 能同时唤醒创建者和加入者。
#[tokio::test]
async fn dispose_retires_an_unpublished_generation_and_allows_a_retry() {
    let test_context = support::test_context().await;
    let runtime = runtime(&test_context);
    let mut creator = Box::pin(runtime.run_agent(request()));
    let mut waiter = Box::pin(runtime.run_agent(request()));
    assert!(poll!(&mut creator).is_pending());
    assert!(poll!(&mut waiter).is_pending());

    promptly(runtime.dispose(&"s".into())).await.unwrap();
    let creation_error = promptly(creator).await.unwrap_err();
    assert_eq!(creation_error, AgentError::ClosingDuringCreation);
    assert_eq!(promptly(waiter).await.unwrap_err(), creation_error);
    assert!(runtime.get(&"s".into()).is_none());

    let receipt = promptly(runtime.run_agent(request())).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    assert_eq!(
        handle.status().identity.agent_instance_id,
        receipt.instance_id
    );
    promptly(runtime.shutdown(ShutdownMode::Graceful))
        .await
        .unwrap();
}

/// 关停期间应唤醒所有创建等待者，并禁止它们发布实例。
#[tokio::test]
async fn shutdown_wakes_session_creation_waiters_and_blocks_publication() {
    let test_context = support::test_context().await;
    let runtime = runtime(&test_context);
    let mut creator = Box::pin(runtime.run_agent(request()));
    let mut waiter = Box::pin(runtime.run_agent(request()));
    assert!(poll!(&mut creator).is_pending());
    assert!(poll!(&mut waiter).is_pending());

    promptly(runtime.shutdown(ShutdownMode::AbortActive))
        .await
        .unwrap();
    assert_eq!(
        promptly(creator).await.unwrap_err(),
        AgentError::RuntimeClosed
    );
    assert_eq!(
        promptly(waiter).await.unwrap_err(),
        AgentError::RuntimeClosed
    );
    assert_eq!(runtime.lifecycle(), RuntimeLifecycle::Closed);
    assert!(runtime.get(&"s".into()).is_none());
}

/// 丢弃持有占位的 future 后，其他请求能看见中断并重试。
#[tokio::test]
async fn dropping_the_creation_request_releases_the_reservation_for_retry() {
    let test_context = support::test_context().await;
    let runtime = runtime(&test_context);
    let mut creator = Box::pin(runtime.run_agent(request()));
    let mut waiter = Box::pin(runtime.run_agent(request()));
    assert!(poll!(&mut creator).is_pending());
    assert!(poll!(&mut waiter).is_pending());

    drop(creator);
    assert_eq!(
        promptly(waiter).await.unwrap_err(),
        AgentError::CreationInterrupted
    );
    promptly(runtime.run_agent(request())).await.unwrap();
    promptly(runtime.shutdown(ShutdownMode::Graceful))
        .await
        .unwrap();
}

/// First query succeeds; the second blocks so the test can dispose the live
/// instance while a follow-up request is waiting inside session preparation.
struct BlockSecondQuery {
    queries: AtomicUsize,
    started: mpsc::UnboundedSender<()>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

impl SessionDelegate for BlockSecondQuery {
    async fn query_session(
        &self,
        input: SessionQueryInput,
    ) -> Result<Option<SessionData>, SessionDelegateError> {
        if self.queries.fetch_add(1, Ordering::SeqCst) == 1 {
            self.started.send(()).unwrap();
            let release = self
                .release
                .lock()
                .unwrap()
                .take()
                .expect("test installs one release signal");
            let _ = release.await;
        }
        Ok(Some(SessionData {
            session_id: input.session_id,
            exists: true,
            in_memory: true,
        }))
    }

    async fn resume_session(
        &self,
        _: SessionResumeInput,
    ) -> Result<SessionData, SessionDelegateError> {
        panic!("in-memory session is already available")
    }

    async fn create_session(
        &self,
        _: SessionCreateInput,
    ) -> Result<SessionData, SessionDelegateError> {
        panic!("in-memory session already exists")
    }
}

#[tokio::test]
async fn dispose_during_live_session_query_returns_closed_not_stale() {
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let (release, release_rx) = oneshot::channel();
    let sessions = BlockSecondQuery {
        queries: AtomicUsize::new(0),
        started,
        release: Mutex::new(Some(release_rx)),
    };
    let test_context = support::test_context().await;
    let runtime = AgentRuntimeService::with_delegates(
        test_context.ctx.clone(),
        RuntimeConfig::default(),
        DefaultLoopFactory::default(),
        sessions,
    )
    .unwrap();

    let _first = promptly(runtime.run_agent(request())).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let mut second = Box::pin(runtime.run_agent(request()));

    tokio::select! {
        _ = started_rx.recv() => {}
        result = &mut second => panic!("second request finished before the blocked query: {result:?}"),
    }

    promptly(handle.dispose()).await.unwrap();
    release.send(()).unwrap();
    let error = promptly(second).await.unwrap_err();
    assert!(
        matches!(error, AgentError::Disposed | AgentError::Closing),
        "expected a closed-state error, got {error:?}"
    );
}
