//! `context-attachments` 的 Cordis 适配入口：在会话创建/恢复与轮次开始/结束事件上触发附件
//! 收集，并把 ContextAttachments 绑定进 `ContextAttachmentsService` 发布到运行代次。
//!
//! 服务类型与事件由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 注册监听、提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `ContextAttachmentsService::NAME` 解析，不需要依赖本插件。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session_management::context::context_attachments::{
    CollectType, SessionCreateEvent, SessionRestoreEvent,
};
use context_management_contracts::session_management::pending_deps::{
    TurnEndEvent, TurnStartEvent,
};
use context_management_contracts::session_management::service::context::ContextAttachmentsService;
use context_management_contracts::session_management::service::session::{
    SessionClosedEvent, SessionCreatedEvent, SessionService, SessionStateRestoredEvent,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};

use crate::codeagent::context_attachments::ContextAttachments;

#[derive(Debug, thiserror::Error)]
pub enum ContextAttachmentsPluginError {
    #[error("context-attachments dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    #[error("cannot register context-attachments service")]
    Registration(#[from] ResourceError),
}

/// 挂载附件服务的 Cordis 插件。
pub struct ContextAttachmentsPlugin;

impl Plugin for ContextAttachmentsPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ContextAttachmentsPluginError;

    fn name(&self) -> &str {
        ContextAttachmentsService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 附件消息经 SessionService 写入：会话服务就绪后本插件才启动。
        InjectSpec::none().require::<SessionService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = context.service_snapshot::<SessionService>()?;
        let attachments = Arc::new(ContextAttachments::new(session, context.clone()));

        // 收集与写入的失败已在业务层记录（fail-open），不向事件发布方传播。
        context.on(Listener::<SessionCreatedEvent>::observer({
            let attachments = Arc::clone(&attachments);
            move |_, payload| {
                let attachments = Arc::clone(&attachments);
                async move {
                    let _ = attachments
                        .on_session_create(SessionCreateEvent {
                            session_id: payload.session_id,
                            messages: Vec::new(),
                            collect_type: CollectType::SessionCreate,
                        })
                        .await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<SessionStateRestoredEvent>::observer({
            let attachments = Arc::clone(&attachments);
            move |_, payload| {
                let attachments = Arc::clone(&attachments);
                async move {
                    let _ = attachments
                        .on_session_restore(SessionRestoreEvent {
                            session_id: payload.session_id,
                            messages: Vec::new(),
                            collect_type: CollectType::SessionRestore,
                        })
                        .await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;

        // agentloop 的用户输入轮：载荷原样交给编排层，附件收集入口即此订阅（设计 §3258 事件表）。
        context.on(Listener::<TurnStartEvent>::observer({
            let attachments = Arc::clone(&attachments);
            move |_, payload| {
                let attachments = Arc::clone(&attachments);
                async move {
                    let _ = attachments.on_turn_start(payload).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;
        // agentloop 的工具循环轮：只收集全线程与主线程附件，不重复收集用户输入。
        context.on(Listener::<TurnEndEvent>::observer({
            let attachments = Arc::clone(&attachments);
            move |_, payload| {
                let attachments = Arc::clone(&attachments);
                async move {
                    let _ = attachments.on_turn_end(payload).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;

        // 会话关闭：丢弃该会话的预取槽位、累计字节与自留项日期状态。
        context.on(Listener::<SessionClosedEvent>::observer({
            let attachments = Arc::clone(&attachments);
            move |_, payload| {
                attachments.on_session_closed(&payload.session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;

        context.provide(Arc::new(ContextAttachmentsService {
            api: Box::new((*attachments).clone()),
        }))?;
        Ok(())
    }
}
