//! 在会话准备被阻塞时关闭实例或运行时，验证占位能唤醒等待者并防止迟到发布。

use agent_runtime_contracts::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeController, v2::loop_runtime::DefaultLoopFactory,
};
use futures_util::poll;
use std::{future::Future, time::Duration};
use tokio::time::timeout;

mod support;
use support::loop_services::BlockingContext;

/// 每次提交都会经过一次会话获取；指定第几次获取时停住。
fn runtime(
    ctx: &cordis_plugin_sdk::PluginRunContext,
) -> AgentRuntimeController<DefaultLoopFactory> {
    AgentRuntimeController::with_delegates(
        ctx.clone(),
        RuntimeConfig::default(),
        DefaultLoopFactory::default(),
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

/// 首次获取会话时一直停住，使后续请求加入同一次尚未完成的创建。
async fn stalled_runtime() -> (
    AgentRuntimeController<DefaultLoopFactory>,
    BlockingContext,
    cordis_plugin_sdk::Runtime,
) {
    let (context, started) = BlockingContext::new(1);
    let (ctx, host) = support::blocking_context_test_context(context.clone()).await;
    drop(started);
    (runtime(&ctx), context, host)
}

/// 在创建者首次等待处暂停，验证 dispose 能同时唤醒创建者和加入者。
#[tokio::test]
async fn dispose_retires_an_unpublished_generation_and_allows_a_retry() {
    let (runtime, context, _host) = stalled_runtime().await;
    let mut creator = Box::pin(runtime.run_agent(request()));
    let mut waiter = Box::pin(runtime.run_agent(request()));
    assert!(poll!(&mut creator).is_pending());
    assert!(poll!(&mut waiter).is_pending());

    promptly(runtime.dispose(&"s".into())).await.unwrap();
    context.release();
    let creation_error = promptly(creator).await.unwrap_err();
    assert_eq!(creation_error, AgentError::ClosingDuringCreation);
    assert_eq!(promptly(waiter).await.unwrap_err(), creation_error);
    assert!(runtime.get(&"s".into()).is_none());

    promptly(runtime.run_agent(request())).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    assert_eq!(
        handle.status().identity.agent_instance_id,
        runtime.list().unwrap()[0].identity.agent_instance_id
    );
    promptly(runtime.shutdown(ShutdownMode::Graceful))
        .await
        .unwrap();
}

/// 关停期间应唤醒所有创建等待者，并禁止它们发布实例。
#[tokio::test]
async fn shutdown_wakes_session_creation_waiters_and_blocks_publication() {
    let (runtime, context, _host) = stalled_runtime().await;
    let mut creator = Box::pin(runtime.run_agent(request()));
    let mut waiter = Box::pin(runtime.run_agent(request()));
    assert!(poll!(&mut creator).is_pending());
    assert!(poll!(&mut waiter).is_pending());

    promptly(runtime.shutdown(ShutdownMode::AbortActive))
        .await
        .unwrap();
    context.release();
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
    let (runtime, context, _host) = stalled_runtime().await;
    let mut creator = Box::pin(runtime.run_agent(request()));
    let mut waiter = Box::pin(runtime.run_agent(request()));
    assert!(poll!(&mut creator).is_pending());
    assert!(poll!(&mut waiter).is_pending());

    drop(creator);
    assert_eq!(
        promptly(waiter).await.unwrap_err(),
        AgentError::CreationInterrupted
    );
    context.release();
    promptly(runtime.run_agent(request())).await.unwrap();
    promptly(runtime.shutdown(ShutdownMode::Graceful))
        .await
        .unwrap();
}

/// 实例存活期间的一次输入停在会话获取中；此时释放实例，输入应得到“已关闭”而不是“已过期”。
#[tokio::test]
async fn dispose_during_live_session_query_returns_closed_not_stale() {
    let (context, mut started) = BlockingContext::new(2);
    let (ctx, _host) = support::blocking_context_test_context(context.clone()).await;
    let runtime = runtime(&ctx);
    promptly(runtime.run_agent(request())).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let mut second = Box::pin(runtime.run_agent(request()));

    tokio::select! {
        _ = started.recv() => {}
        result = &mut second => panic!("second request finished before the blocked query: {result:?}"),
    }

    promptly(handle.dispose()).await.unwrap();
    context.release();
    let error = promptly(second).await.unwrap_err();
    assert!(
        matches!(error, AgentError::Disposed | AgentError::Closing),
        "expected a closed-state error, got {error:?}"
    );
}

/// 让加入者或后台任务完成创建，随后依次执行两个不同来源的排队输入。
#[tokio::test]
async fn shared_creation_and_fifo_keep_each_submissions_parent() {
    use agent_observation::{Context, current, current_context, with_incoming_context};
    use support::controlled_loop::controlled_with_context;

    const SESSION: &str = "obs-shared-creation";
    let (context, _started) = BlockingContext::new(1);
    let (ctx, _host) = support::blocking_context_test_context(context.clone()).await;
    let (runtime, mut calls) = controlled_with_context(ctx, RuntimeConfig::default());
    let input = || {
        let mut input = request();
        input.session_id = SESSION.into();
        input.steer = Some(false);
        input
    };
    let first = Context::root("test", "first");
    let second = Context::root("test", "second");
    let mut creator = Box::pin(with_incoming_context(
        Some(first.as_incoming()),
        runtime.run_agent(input()),
    ));
    let mut joiner = Box::pin(with_incoming_context(
        Some(second.as_incoming()),
        runtime.run_agent(input()),
    ));
    assert!(poll!(&mut creator).is_pending());
    assert!(poll!(&mut joiner).is_pending());
    assert!(current(SESSION).is_none());
    context.release();
    let queued = promptly(joiner).await.unwrap();
    let started = promptly(creator).await.unwrap();
    let unparented = runtime.run_agent(input()).await.unwrap();
    assert!(matches!(queued.disposition, RunDisposition::Queued { .. }));
    let handle = runtime.get(&SESSION.into()).unwrap();
    for (submission, parent) in [
        (started, Some(&first)),
        (queued, Some(&second)),
        (unparented, None),
    ] {
        let driver = promptly(calls.recv()).await.unwrap();
        assert_eq!(driver.input.submission_id, submission.submission_id);
        let root = driver.observation.as_ref().unwrap();
        assert_eq!(root.operation_id(), Some(driver.input.run_id.as_str()));
        assert_eq!(root.turn_id(), None);
        assert_eq!(root.parent_span_id(), parent.map(Context::span_id));
        assert_eq!(current(SESSION).unwrap().span_id(), root.span_id());
        assert!(current_context().is_none());
        if parent.is_none() {
            // Loop panic 使实例隔离，即使保留活动槽也必须结束观测。
            drop(driver.reply);
        } else {
            handle.abort().await.unwrap();
            let mut report = driver.report();
            report.outcome = LoopOutcome::Interrupted;
            driver.reply.send(report).unwrap();
        }
        promptly(handle.wait(submission.submission_id))
            .await
            .unwrap();
    }
    assert!(current(SESSION).is_none());
    handle.dispose().await.unwrap();
}
