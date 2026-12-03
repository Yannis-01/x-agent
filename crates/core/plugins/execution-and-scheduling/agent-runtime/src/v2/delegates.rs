//! 外部执行服务的占位实现，遵循生产适配器相同的取消与返回协议。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use core_contracts::{CancellationToken, KernelMessage, SessionId};
use futures_util::future::BoxFuture;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

type ModelResult = Result<ModelRequestOutput, ModelRequestFailure>;
type ModelCall =
    dyn Fn(ModelRequestInput, CancellationToken) -> BoxFuture<'static, ModelResult> + Send + Sync;

/// 将宿主提供的模型封装为可克隆的 Cordis 配置，保留阶段的提交、取消与用量协议。
#[derive(Clone)]
pub struct SharedModel(Arc<ModelCall>);

impl SharedModel {
    /// 运行时激活后，各会话共享此模型适配器。
    pub fn new(model: impl ModelRequestDelegate + 'static) -> Self {
        let model = Arc::new(model);
        Self(Arc::new(move |input, cancel| {
            let model = model.clone();
            Box::pin(async move { model.execute_model_request(input, cancel).await })
        }))
    }
}

impl Default for SharedModel {
    fn default() -> Self {
        Self::new(EmptyDelegates)
    }
}

impl ModelRequestDelegate for SharedModel {
    async fn execute_model_request(
        &self,
        input: ModelRequestInput,
        cancel: CancellationToken,
    ) -> ModelResult {
        (self.0)(input, cancel).await
    }
}

/// 供显式注入模型的运行时在本进程保存问答。按会话隔离，实例重建时仍可读取。
#[derive(Clone, Default)]
pub struct ConversationHistory(Arc<Mutex<HashMap<SessionId, Vec<KernelMessage>>>>);

impl ConversationHistory {
    /// worker 在放行队首前成对写入用户输入和成功结算的助手回复。
    pub(crate) fn record(&self, session: &SessionId, prompt: String, reply: String) {
        let mut sessions = self.0.lock().unwrap();
        sessions
            .entry(session.clone())
            .or_default()
            .extend([KernelMessage::User(prompt), KernelMessage::Assistant(reply)]);
    }
}

/// 缺省走空上下文 delegate，配置模型时以带角色的消息装配进程内对话。
#[derive(Default)]
pub struct DefaultContext(pub(crate) Option<ConversationHistory>);

impl ContextAssemblyDelegate for DefaultContext {
    async fn execute_context_assembly(
        &self,
        input: ContextAssemblyInput,
        cancel: CancellationToken,
    ) -> Result<ContextAssemblyOutput, ContextAssemblyError> {
        match &self.0 {
            Some(history) => history.execute_context_assembly(input, cancel).await,
            None => EmptyDelegates.execute_context_assembly(input, cancel).await,
        }
    }
}

impl ContextAssemblyDelegate for ConversationHistory {
    async fn execute_context_assembly(
        &self,
        input: ContextAssemblyInput,
        cancel: CancellationToken,
    ) -> Result<ContextAssemblyOutput, ContextAssemblyError> {
        if cancel.is_cancelled() {
            return Err(ContextAssemblyError::Cancelled);
        }
        let mut messages = Vec::new();
        if !input.context.system_prompt.is_empty() {
            messages.push(KernelMessage::System(input.context.system_prompt));
        }
        if let Some(history) = self
            .0
            .lock()
            .unwrap()
            .get(&input.context.identity.session_id)
        {
            messages.extend_from_slice(history);
        }
        messages.push(KernelMessage::User(input.prompt.text));
        messages.extend(input.history.into_iter().filter_map(|turn| {
            (!turn.model_response.is_empty())
                .then_some(KernelMessage::Assistant(turn.model_response))
        }));
        Ok(ContextAssemblyOutput {
            messages,
            ..Default::default()
        })
    }
}

/// 返回空上下文与空模型结果；工具调用逐项标记跳过，保留各自位置。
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

/// 未配置模型时的本地手测占位；按环境变量延迟模型请求，便于观察 abort 链路。
#[derive(Clone, Copy, Default)]
pub struct DelayedMockModel;

impl ModelRequestDelegate for DelayedMockModel {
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
        if let Some(delay) = mock_model_delay() {
            tracing::info!(
                target: "codeagent_observability",
                delay_ms = delay.as_millis() as u64,
                "mock model delay started"
            );
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = cancel.cancelled() => {
                    tracing::info!(
                        target: "codeagent_observability",
                        "mock model delay cancelled"
                    );
                    return Err(ModelRequestFailure::before_submit(
                        ModelRequestError::Cancelled,
                    ));
                }
            }
            tracing::info!(
                target: "codeagent_observability",
                "mock model delay ended"
            );
        }
        Ok(ModelRequestOutput::default())
    }
}

fn mock_model_delay() -> Option<std::time::Duration> {
    std::env::var("CODEAGENT_MOCK_MODEL_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|millis| *millis > 0)
        .map(std::time::Duration::from_millis)
}
