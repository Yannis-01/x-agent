//! `context-attachments` 的 Cordis 适配入口：订阅 agent loop 的生命周期，把收集结果写入会话，
//! 并把 ContextAttachments 绑定进 `ContextAttachmentsService` 发布到运行代次。
//!
//! 服务类型与事件由共享契约层定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 注册监听、提供服务实例；
//! 调用方只依赖契约即可按 `ContextAttachmentsService::NAME` 解析，不需要依赖本插件。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleHook;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextTokenMeterService,
};
use context_management_contracts::session::SessionCreatedPayload;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};

use crate::codeagent::context_attachments::{ContextAttachments, LifecycleCollect};
use crate::codeagent::event_envelope::unpack;
use context_management_contracts::EventEnvelope;

#[derive(Debug, thiserror::Error)]
pub enum ContextAttachmentsPluginError {
    #[error("context-attachments dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    #[error("cannot register context-attachments service")]
    Registration(#[from] ResourceError),
    #[error("cannot register the attachment serializers")]
    SerializerRegistration,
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
        // 预算裁剪与静态段限流按 context-token-meter 的计量结果执行：声明为可选依赖，
        // 宿主未提供计量服务时插件照常激活，本次收集的附件全部保留。
        // 计量服务须先于本插件发布：晚发布会让框架重启本插件，旧实例上登记的静态段随之失效。
        // 工具目录同样声明为可选依赖：`token_usage` 自留项要把工具定义计入用量，目录缺席时
        // 该自留项按「本轮不产出」处理；目录须与计量服务一样先于本插件发布。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<ContextTokenMeterService>()
            .optional::<ToolCatalogService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = context.service_snapshot::<SessionService>()?;
        let attachments = Arc::new(ContextAttachments::new(session, context.clone()));
        // 自留项的序列化服务和其他提供方一样经登记接口登记，产出也走同一个收集事件。
        if attachments.register_self_retained_serializers().is_err() {
            agent_telemetry::event!(Error, "attachment_serializer_registration_failed");
            tracing::error!(
                target: crate::codeagent::context_attachments::LOG_TARGET,
                { "error.type" = "serializer_registration" },
                "attachment_serializer_registration_failed"
            );
            return Err(ContextAttachmentsPluginError::SerializerRegistration);
        }
        ContextAttachments::subscribe_self_retained(&attachments, &context)?;

        // 会话创建：系统提示词不再注入日期，首日日期改由一条静音附件给出。`session-management/session/created`
        // 由会话等待订阅方完成，因此这次写入发生在 `create_session` 返回之前。
        context.on(Listener::<SessionCreatedEvent>::observer({
            let attachments = Arc::clone(&attachments);
            move |_, envelope: EventEnvelope<SessionCreatedPayload>| {
                let (session_id, _) = unpack(envelope);
                let attachments = Arc::clone(&attachments);
                Box::pin(async move {
                    attachments.on_session_created(&session_id).await;
                    Ok(())
                })
            }
        })
        .options(ListenerOptions::global()))?;

        // 用户输入提交 / 轮次开始 / 轮次结束三个时机都来自 agent loop 的生命周期：
        // 本插件只订阅，不要求执行侧发出任何附件相关事件。生命周期是 waterfall，
        // 这里只旁路收集，载荷原样传给下一个订阅方；收集与写入的失败已在业务层记录
        // （fail-open），不影响运行。写入侧的日期去重保证两个时机并发收集时只落一条跨日通知。
        context.on(Listener::<LoopLifecycleWaterfall>::around({
            let attachments = Arc::clone(&attachments);
            move |_, hook: LoopLifecycleHook, next| {
                let attachments = Arc::clone(&attachments);
                Box::pin(async move {
                    if let Some(collect) = LifecycleCollect::of(&hook) {
                        let _ = attachments.on_lifecycle(collect).await;
                    }
                    next.run(hook).await
                })
            }
        })
        .options(ListenerOptions::global()))?;

        // 会话关闭：丢弃该会话的自留项日期状态。
        context.on(Listener::<SessionClosedEvent>::observer({
            let attachments = Arc::clone(&attachments);
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                attachments.on_session_closed(&session_id);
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
