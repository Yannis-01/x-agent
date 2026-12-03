//! 将历史容量限制为一条，验证已注册的等待者仍能领取被立即淘汰的结果。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeService, DefaultLoopFactory, InMemorySessionDelegate,
};

mod support;

#[tokio::test]
async fn already_waiting_observer_receives_queued_report_even_after_eviction() {
    let config = RuntimeConfig {
        outcome_capacity: 1,
        ..Default::default()
    };
    let test_context = support::test_context().await;
    let runtime = AgentRuntimeService::with_delegates(
        test_context.ctx.clone(),
        config,
        DefaultLoopFactory::default(),
        InMemorySessionDelegate::default(),
    )
    .unwrap();
    let request = RunAgentRequest::new(
        "session".into(),
        Prompt::text("hello"),
        AgentOptions::new("agent".into(), "assistant"),
    );
    let session = request.session_id.clone();
    runtime.run_agent(request.clone()).await.unwrap();
    let first_queued = runtime.run_agent(request.clone()).await.unwrap();
    let last_queued = runtime.run_agent(request).await.unwrap();
    assert!(matches!(
        first_queued.disposition,
        RunDisposition::Queued { position: 1 }
    ));
    assert!(matches!(
        last_queued.disposition,
        RunDisposition::Queued { position: 2 }
    ));

    let handle = runtime.get(&session).unwrap();
    let wait = handle.wait(first_queued.submission_id.clone());
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());

    handle.dispose().await.unwrap();
    let delivered = wait.await.unwrap();
    assert_eq!(delivered.submission_id, first_queued.submission_id);
    assert_eq!(
        delivered.outcome,
        SubmissionOutcome::NotProcessed(NotProcessedReason::Closing)
    );
    assert_eq!(
        handle.wait(first_queued.submission_id).await.unwrap_err(),
        AgentError::ReportExpired
    );
}
