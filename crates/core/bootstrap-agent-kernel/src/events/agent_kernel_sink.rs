//! AgentKernel 生产 EventSink 的宿主适配（PR-5，contract_freeze.md 3.6–3.9）。
//!
//! 以现有 SseEventBusService 的 journal 与发布键去重实现内核 PublicationBus 接缝。
//! 目录校验、窗口去重与在线广播沿用同一条公开路径；内核白名单类型均已在宿主公开
//! 目录登记。服务槽 `agent_kernel.event_sink.v1` 由 agent-kernel 的
//! AgentKernelEventSinkPlugin 发布，宿主在装配时注入本接缝。
//!
//! 待裁决：每 Turn／workspace 的 Scope 绑定由宿主在接纳 Run 时建立；此处的全局
//! 装配以 None workspace 发布服务槽，具体工作区绑定随 AgentKernel 宿主接入完成。

use std::sync::Arc;

use agent_event_journal::{EventJournal, JournalError};
use codeagent_plugin_agent_kernel::{PublicationBus, PublicationFailure};
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use core_contracts::sse_event::{EventAppendError, EventAppendInput, EventAppendReceipt};

/// 以 SseEventBusService 实现内核发布接缝：accept_sync 走目录校验＋窗口去重＋广播。
pub struct SsePublicationBus {
    service: SseEventBusService,
}

impl SsePublicationBus {
    /// 包装已挂载的 SSE 事件总线服务。
    pub fn new(service: SseEventBusService) -> Self {
        Self { service }
    }
}

impl PublicationBus for SsePublicationBus {
    fn journal(&self) -> Arc<EventJournal> {
        self.service.journal()
    }

    fn preview(&self, event: core_contracts::sse_event::PublicEventEnvelope) {
        self.service.preview_text(event);
    }

    fn publish(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, PublicationFailure> {
        match self
            .service
            .accept_sync(workspace.clone(), key.clone(), issued_at, input.clone())
        {
            Ok(receipt) => Ok(receipt),
            // 内核只发布白名单已登记类型，目录校验必过；InvalidContext 来自 journal。
            // 首次 accept_sync 失败未写入，再探一次 journal 取回精确失败分类。
            Err(EventAppendError::InvalidContext) => {
                match self
                    .service
                    .journal()
                    .append(workspace, key, issued_at, input)
                {
                    Ok(receipt) => Ok(receipt),
                    Err(JournalError::PublicationConflict) => Err(PublicationFailure::Conflict),
                    Err(JournalError::PublicationExpired) => Err(PublicationFailure::WindowExpired),
                    Err(_) => Err(PublicationFailure::Invalid),
                }
            }
            Err(EventAppendError::Retired) => Err(PublicationFailure::Retired),
            Err(_) => Err(PublicationFailure::Unavailable),
        }
    }
}
