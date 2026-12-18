//! AgentKernel 生产 EventSink 的宿主适配（PR-5，contract_freeze.md 3.6–3.9）。
//!
//! 发布接缝走宿主签发的作用域绑定：`binding.publish_input` 把发布排进进程唯一写
//! 线程，经 `PublicEventRequested` cordis 事件交给总线桥接监听（目录校验＋窗口
//! 去重＋在线广播），回执随发布请求返回——与统一信封路径同一条 cordis 事件通道，
//! 不再直连总线服务，也不再为失败分类直写 journal。journal 的精确失败分类
//! （冲突/超窗）已并入 `EventAppendError`，接缝直接映射。服务槽
//! `agent_kernel.event_sink.v1` 由 agent-kernel 的 AgentKernelEventSinkPlugin
//! 发布，宿主在装配时注入本接缝。
//!
//! 待裁决：每 Turn／workspace 的 Scope 绑定由宿主在接纳 Run 时建立；此处的全局
//! 装配以 None workspace 发布服务槽，具体工作区绑定随 AgentKernel 宿主接入完成。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use agent_event_journal::EventJournal;
use codeagent_plugin_agent_kernel::{PublicationBus, PublicationFailure};
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use core_contracts::sse_event::{EventAppendError, EventAppendInput, EventAppendReceipt};
use core_runtime_services::event_scopes::EventScopeRegistry;

/// 以 SseEventBusService 与作用域目录实现内核发布接缝：发布经作用域绑定进
/// 总线的唯一写线程（cordis 事件路径），目录校验、窗口去重与在线广播沿用同
/// 一条公开路径。
pub struct SsePublicationBus {
    service: SseEventBusService,
    scopes: Arc<dyn EventScopeRegistry>,
}

impl SsePublicationBus {
    /// 包装已挂载的 SSE 事件总线服务与宿主作用域目录。
    pub fn new(service: SseEventBusService, scopes: Arc<dyn EventScopeRegistry>) -> Self {
        Self { service, scopes }
    }

    /// 按事件的归属事实解析发布用的作用域绑定：会话绑定优先（事实带会话且已
    /// 绑定），其次工作区绑定，最后进程绑定——与统一信封发布口同一规则。
    fn resolve_binding(
        &self,
        workspace: Option<&str>,
        session: Option<&str>,
    ) -> core_runtime_services::event_scopes::EventScopeBinding {
        if let Some(binding) = session.and_then(|session| self.scopes.session(session)) {
            return binding;
        }
        if let Some(workspace) = workspace
            && let Ok(binding) = self.scopes.workspace(workspace)
        {
            return binding;
        }
        self.scopes.process()
    }
}

fn map_append_error(error: EventAppendError) -> PublicationFailure {
    match error {
        EventAppendError::PublicationConflict => PublicationFailure::Conflict,
        EventAppendError::PublicationExpired => PublicationFailure::WindowExpired,
        EventAppendError::Retired => PublicationFailure::Retired,
        EventAppendError::InvalidContext => PublicationFailure::Invalid,
        _ => PublicationFailure::Unavailable,
    }
}

impl PublicationBus for SsePublicationBus {
    fn journal(&self) -> Arc<EventJournal> {
        self.service.journal()
    }

    fn preview(&self, event: core_contracts::sse_event::PublicEventEnvelope) {
        self.service.preview_text(event);
    }

    fn publish<'a>(
        &'a self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Pin<Box<dyn Future<Output = Result<EventAppendReceipt, PublicationFailure>> + Send + 'a>>
    {
        Box::pin(async move {
            let binding = self.resolve_binding(workspace.as_deref(), input.session_id.as_deref());
            let receipt = binding
                .publish_input(key, issued_at, input)
                .await
                .map_err(map_append_error)?;
            Ok(receipt)
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/agent_kernel/agent_kernel_sink/tests.rs"]
mod tests;
