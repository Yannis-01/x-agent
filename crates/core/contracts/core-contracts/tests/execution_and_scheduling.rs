//! 验证调度请求的序列化兼容性与成功报告的资源释放语义。

use core_contracts::SessionId;
use core_contracts::execution_and_scheduling::*;

#[test]
fn run_agent_request_round_trips_through_json() {
    let request = RunAgentRequest::new(
        SessionId::from("session-1"),
        Prompt::text("hello"),
        AgentOptions::new(AgentId::from("agent-1"), "assistant"),
    );
    let encoded = serde_json::to_string(&request).unwrap();
    let decoded: RunAgentRequest = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, request);
}

#[test]
fn completed_report_is_safe_to_release() {
    let report = LoopReport::completed(
        RuntimeId::from("rt"),
        SessionId::from("s"),
        AgentInstanceId::from("i"),
        SubmissionId::from("sub"),
        RunId::from("run"),
    );
    assert!(report.cleanup.safe_to_release);
    assert_eq!(report.outcome, LoopOutcome::Completed);
}
