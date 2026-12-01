use codeagent_plugin_agent_runtime_v2::{AgentRuntime, loop_runtime::DefaultLoopFactory};
use core_contracts::execution_and_scheduling::*;
use futures_util::poll;
use std::{
    future::{Future, pending},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::time::timeout;

/// Suspend the first query until its owner drops it. Any later generation can proceed.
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

fn runtime() -> AgentRuntime<DefaultLoopFactory, BlockFirstQuery> {
    AgentRuntime::new(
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

#[tokio::test]
async fn dispose_retires_an_unpublished_generation_and_allows_a_retry() {
    let runtime = runtime();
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

#[tokio::test]
async fn shutdown_wakes_session_creation_waiters_and_blocks_publication() {
    let runtime = runtime();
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

#[tokio::test]
async fn dropping_the_creation_request_releases_the_reservation_for_retry() {
    let runtime = runtime();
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
