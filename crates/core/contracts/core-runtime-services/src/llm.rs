//! Cordis 推理入口。调用身份及工作区授权由可信宿主提供。
//!
//! 契约由 `model-access-contracts` 发布；这里只保留原引用路径，保证发布方和消费方
//! 使用同一个服务类型，Cordis 按 Rust 类型而不是服务名查找服务。
//!
//! 传入工作区时须提供与主体、工作区一致的模型可见范围；已接纳的 Core Turn
//! 由调度器直接提供经核验的本轮运行时。

use core_contracts::{CallContext, ModelRef, RequestId, SessionId, SubjectId, WorkspaceId};
use std::future::Future;

pub use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};

/// Trusted model state supplied by the agent running the current request.
#[derive(Clone)]
pub enum SessionModelFallback {
    /// The agent does not yet have a selected model.
    Initial,
    /// The model held by this live agent instance.
    Selected(ModelRef),
}

struct AgentModelScope {
    session_id: SessionId,
    request_id: RequestId,
    subject_id: SubjectId,
    workspace_id: Option<WorkspaceId>,
    fallback: SessionModelFallback,
}

tokio::task_local! {
    static AGENT_MODEL_SCOPE: AgentModelScope;
    static MODEL_CALL_SUBAGENT: Option<String>;
}

/// 子代理身份只在该代理执行期间可见，用于本机模型诊断。
pub async fn with_model_call_subagent<F: Future>(agent_id: Option<String>, future: F) -> F::Output {
    MODEL_CALL_SUBAGENT.scope(agent_id, future).await
}

/// 返回当前模型调用作用域内的子代理 ID。
pub fn model_call_subagent() -> Option<String> {
    MODEL_CALL_SUBAGENT.try_with(Clone::clone).ok().flatten()
}

impl SessionModelFallback {
    /// Expose the agent's model only within a trusted, authorized session call.
    pub async fn scope<F: Future>(self, context: &CallContext, future: F) -> F::Output {
        let Some(session_id) = context.session_id.clone() else {
            return future.await;
        };
        AGENT_MODEL_SCOPE
            .scope(
                AgentModelScope {
                    session_id,
                    request_id: context.request_id.clone(),
                    subject_id: context.subject_id.clone(),
                    workspace_id: context.workspace_id.clone(),
                    fallback: self,
                },
                future,
            )
            .await
    }

    /// Accept a fallback only for the same request, session, and authorized caller.
    pub fn for_call(context: &CallContext) -> Option<Self> {
        let session_id = context.session_id.as_ref()?;
        AGENT_MODEL_SCOPE
            .try_with(|scope| {
                (scope.session_id == *session_id
                    && scope.request_id == context.request_id
                    && scope.subject_id == context.subject_id
                    && scope.workspace_id == context.workspace_id)
                    .then(|| scope.fallback.clone())
            })
            .ok()
            .flatten()
    }
}
