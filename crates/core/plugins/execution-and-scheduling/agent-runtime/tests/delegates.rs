//! 校验空适配器的取消响应、模型用量与工具结果槽位。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::v2::delegates::EmptyDelegates;
use core_contracts::CancellationToken;

#[tokio::test]
async fn empty_delegates_preserve_slots_and_observe_cancellation() {
    let d = EmptyDelegates;
    let cancel = CancellationToken::new();
    assert!(
        d.execute_context_assembly(Default::default(), cancel.clone())
            .await
            .unwrap()
            .messages
            .is_empty()
    );
    assert!(
        d.execute_model_request(Default::default(), cancel.clone())
            .await
            .unwrap()
            .tool_calls
            .is_empty()
    );
    let input = ToolExecutionInput {
        tool_calls: vec!["a".into(), "b".into()],
        ..Default::default()
    };
    assert_eq!(
        d.execute_tool_execution(input, cancel.clone())
            .await
            .unwrap()
            .results,
        [ToolResult::Skipped, ToolResult::Skipped]
    );
    cancel.cancel();
    assert_eq!(
        d.execute_context_assembly(Default::default(), cancel.clone())
            .await,
        Err(ContextAssemblyError::Cancelled)
    );
    assert_eq!(
        d.execute_model_request(Default::default(), cancel.clone())
            .await,
        Err(ModelRequestFailure::before_submit(
            ModelRequestError::Cancelled
        ))
    );
    assert_eq!(
        d.execute_tool_execution(Default::default(), cancel).await,
        Err(ToolExecutionError::Cancelled)
    );
}
