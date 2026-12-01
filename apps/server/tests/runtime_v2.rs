use core_bootstrap::LocalService;
use core_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionOutcome,
};

#[tokio::test]
async fn writable_server_publishes_a_runtime_that_settles_a_submission() {
    let data = tempfile::tempdir().unwrap();
    let server = LocalService::open(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "runtime-v2-server-token",
    )
    .await
    .unwrap();
    let runtime: std::sync::Arc<codeagent_plugin_agent_runtime_v2::runtime::AgentRuntime> =
        server.agent_runtime().unwrap();
    let request = RunAgentRequest::new(
        "session".into(),
        Prompt::text("hello"),
        AgentOptions::new("a".into(), "assistant"),
    );
    let session = request.session_id.clone();
    let receipt = runtime.run_agent(request.clone()).await.unwrap();
    let report = runtime
        .get(&session)
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(run) if run.safe_exit));
    server.serve_until(async {}).await.unwrap();
    assert!(runtime.run_agent(request).await.is_err());
}
