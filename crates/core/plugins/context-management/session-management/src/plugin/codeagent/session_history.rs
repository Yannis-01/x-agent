//! `session-history` 的 Cordis 适配入口：装配 `SessionHistory` 并把 `SessionHistoryService` 发布到
//! 运行代次。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` → `inject` 无外部依赖 →
//! `apply` 装配业务实例并发布服务；调用方只依赖契约层即可按 `SessionHistoryService::NAME` 解析，
//! 不需要依赖本插件。会话恢复不重建 effects 注册表（持久化归各变更服务，回退时经
//! `effects_in_range` 查询），因此这里不再 require `TranscriptService`，也不订阅
//! `session/state-restored`。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::session_history::SessionHistoryService;
use context_management_contracts::session::service::{SessionClosedEvent, SessionDeletedEvent};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};

use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session_history::SessionHistory;

/// `session-history` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionHistoryPluginError {
    /// Cordis 资源登记失败。
    #[error("session-history resource registration failed")]
    Resource(#[from] ResourceError),
}

/// `session-history` 插件的 Cordis 入口。
pub struct SessionHistoryPlugin;

impl Plugin for SessionHistoryPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionHistoryPluginError;

    fn name(&self) -> &str {
        SessionHistoryService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 变更的持久化归各变更服务；本插件只持注册表，不依赖转录等外部服务。
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let history = Arc::new(SessionHistory::new());
        let closed = Arc::clone(&history);
        ctx.on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let history = Arc::clone(&closed);
                async move {
                    history.forget_session(&session_id);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;
        let deleted = Arc::clone(&history);
        ctx.on(
            Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let history = Arc::clone(&deleted);
                async move {
                    history.forget_session(&session_id);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;
        ctx.provide(Arc::new(SessionHistoryService {
            api: Box::new((*history).clone()),
        }))?;
        Ok(())
    }
}
