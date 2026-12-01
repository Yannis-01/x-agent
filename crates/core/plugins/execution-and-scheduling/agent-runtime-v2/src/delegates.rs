use core_contracts::{CancellationToken, execution_and_scheduling::*};

/// Service placeholders used until the composition root supplies adapters.
#[derive(Clone, Copy, Default)]
pub struct EmptyDelegates;

impl ContextAssemblyDelegate for EmptyDelegates {
    async fn execute_context_assembly(
        &self,
        _: ContextAssemblyInput,
        cancel: CancellationToken,
    ) -> Result<ContextAssemblyOutput, ContextAssemblyError> {
        if cancel.is_cancelled() {
            return Err(ContextAssemblyError::Cancelled);
        }
        Ok(ContextAssemblyOutput::default())
    }
}
impl ModelRequestDelegate for EmptyDelegates {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        cancel: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        if cancel.is_cancelled() {
            return Err(ModelRequestFailure::before_submit(
                ModelRequestError::Cancelled,
            ));
        }
        Ok(ModelRequestOutput::default())
    }
}
impl ToolExecutionDelegate for EmptyDelegates {
    async fn execute_tool_execution(
        &self,
        input: ToolExecutionInput,
        cancel: CancellationToken,
    ) -> Result<ToolExecutionOutput, ToolExecutionError> {
        if cancel.is_cancelled() {
            return Err(ToolExecutionError::Cancelled);
        }
        Ok(ToolExecutionOutput {
            results: vec![ToolResult::Skipped; input.tool_calls.len()],
            ..Default::default()
        })
    }
}
