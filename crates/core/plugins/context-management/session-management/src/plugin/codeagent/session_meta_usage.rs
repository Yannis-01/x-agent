//! `session-meta-usage` 的 Cordis 适配入口：把 [`SessionMetaUsage`] 接到会话用量更新事件上。

use std::convert::Infallible;

use context_management_contracts::EventEnvelope;
use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::service::session_meta::SessionMetaService;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    ServiceLookupError,
};
use model_selection_contracts::services::ModelSelector;

use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session_meta_usage::{SessionMetaUsage, USAGE_PLUGIN_NAME};

/// `session-meta-usage` 的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionMetaUsagePluginError {
    /// 必需依赖（会话、会话元数据服务）当前代次取不到。
    #[error("session-meta-usage dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    /// 事件订阅的登记失败。
    #[error("session-meta-usage resource registration failed")]
    Resource(#[from] ResourceError),
}

/// `session-meta-usage` 的 Cordis 入口。
pub struct SessionMetaUsagePlugin;

impl Plugin for SessionMetaUsagePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionMetaUsagePluginError;

    fn name(&self) -> &str {
        USAGE_PLUGIN_NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<SessionMetaService>()
            .require::<SessionService>()
            .optional::<ContextTokenMeterService>()
            .optional::<ModelSelector>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let meta = ctx.service_snapshot::<SessionMetaService>()?;
        let sessions = ctx.service_snapshot::<SessionService>()?;
        let meter = ctx.service_snapshot::<ContextTokenMeterService>().ok();
        let usage = SessionMetaUsage::new(meta, sessions, meter, ctx.context().root());
        ctx.on(Listener::<ContextUsageEvent>::observer(
            move |_, envelope: EventEnvelope<ContextUsage>| {
                let usage = usage.clone();
                let (session_id, payload) = unpack(envelope);
                async move {
                    usage.on_usage_updated(&session_id, &payload).await;
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;
        Ok(())
    }
}
