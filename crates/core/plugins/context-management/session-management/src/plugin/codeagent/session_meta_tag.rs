//! `session-meta-tag` 的 Cordis 适配入口：把 [`SessionMetaTag`] 绑定进 `SessionMetaTagService`，
//! 并把保留字门控挂到 `pre/session-meta-change` waterfall 上。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` 生成运行输入 → `inject` 声明
//! 服务依赖 → `apply` 订阅门控并提供服务实例；调用方只依赖契约层即可按
//! `SessionMetaTagService::NAME` 解析。
//!
//! 订阅约定：`pre/session-meta-change` 是 waterfall，用 `Listener::around` 订阅——放行时把
//! 载荷交给 `next`，拦截时直接短路成 `MetaChangeDecision::Reject`。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::session_meta::SessionMetaChangePreEvent;
use context_management_contracts::session::service::{SessionMetaService, SessionMetaTagService};
use context_management_contracts::session::session_meta::{MetaChangeDecision, MetaChangePayload};
use cordis_plugin_sdk::{
    Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service, ServiceLookupError,
};

use crate::codeagent::session_meta_tag::SessionMetaTag;

/// `session-meta-tag` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionMetaTagPluginError {
    /// 保留字门控的订阅未能登记。
    #[error("session-meta-tag resource registration failed")]
    Resource(#[from] ResourceError),
    /// 必需的会话元数据服务在装配期间不可解析。
    #[error("session-meta-tag dependency unavailable")]
    Dependency(#[from] ServiceLookupError),
}

/// `session-meta-tag` 插件的 Cordis 入口。
pub struct SessionMetaTagPlugin;

impl Plugin for SessionMetaTagPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionMetaTagPluginError;

    fn name(&self) -> &str {
        SessionMetaTagService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        // 标签事实全部经 session-meta 读写；会话是否存在由调用方（归档组件、HTTP 层）确认。
        cordis_plugin_sdk::InjectSpec::none().require::<SessionMetaService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let tag = SessionMetaTag::new(context.service_snapshot::<SessionMetaService>()?);
        mount_pre_write_gate(&context, &tag)?;
        context.provide(Arc::new(SessionMetaTagService { api: Box::new(tag) }))?;
        Ok(())
    }
}

/// 把保留字门控挂到 `pre/session-meta-change` waterfall：放行交给 `next`，拦截直接短路。
fn mount_pre_write_gate(ctx: &PluginRunContext, tag: &SessionMetaTag) -> Result<(), ResourceError> {
    let guarded = tag.clone();
    ctx.on(Listener::<SessionMetaChangePreEvent>::around(
        move |_ctx, payload: MetaChangePayload, next| {
            let guarded = guarded.clone();
            Box::pin(async move {
                match guarded.guard_change_pre(&payload).await {
                    MetaChangeDecision::Allow => next.run(payload).await,
                    decision => Ok(decision),
                }
            })
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}
