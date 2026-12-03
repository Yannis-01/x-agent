//! `session-meta-title` 的 Cordis 适配入口：把 `SessionMetaTitle` 绑定进
//! `SessionMetaTitleService`，并把 AI 标题门控挂到 `session.meta.change.pre` waterfall 上。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` → `inject` 声明 `SessionMetaService` 依赖 → `apply` 订阅门控并提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionMetaTitleService::NAME` 解析。
//!
//! 订阅约定：`session.meta.change.pre` 是 waterfall，用 `Listener::around` 订阅——放行时把
//! 载荷交给 `next`，拦截时直接短路成 `MetaChangeDecision::Reject`。
//!
//! # 待接入（agentloop / 模型插件）
//!
//! 以下链路依赖尚未开发的插件，先保留 TODO，不在此伪造实现：
//!
//! 1. 订阅 `session.turn_started`（agentloop 在轮次开始时发布，`core-services` 尚无该事件）：
//!
//!    ```ignore
//!    let generation = title.clone();
//!    ctx.on(Listener::<SessionTurnStartedEvent>::new(move |_ctx, payload| {
//!        let generation = generation.clone();
//!        async move { generation.on_turn_started(&payload.session_id).await; Ok(()) }
//!    }).options(ListenerOptions::global()))?;
//!    ```
//!
//! 2. 门控①②③：`SessionMetaTitle::title` 已有有效标题即跳过；
//! 3. TODO(model)：调 small-fast 小模型生成 3-7 词、按用户主语言的标题——模型插件尚未开发。
//!    入参是已截断到 1000 字符的描述（多消息取尾部、单条取头部）；斜杠命令调用串直接透传，
//!    不交模型（passthrough=true）；失败/超时/限速返回 `None`，不固化偶发错误，并按输入字符数/
//!    输出标题/耗时/结果记遥测；
//! 4. 固化候选：`SessionMetaTitle::save_ai_title`（含门控④写前终点复查）；
//! 5. TODO(agentloop)：生成中的任务需要 pending 追踪，`delete_session` 删除路径在删除前 flush
//!    （`PENDING_TITLE_FLUSH_TIMEOUT` = 5s，超时放弃、不阻塞删除；dispose 清理链不等待标题生成，
//!    AR-SA-04）。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session_management::service::session::SessionMetaService;
use context_management_contracts::session_management::service::session::SessionMetaTitleService;
use context_management_contracts::session_management::service::session::session_meta::SessionMetaChangePreEvent;
use context_management_contracts::session_management::session::session_meta::{
    MetaChangeDecision, MetaChangePayload,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};

use crate::codeagent::session_meta_title::SessionMetaTitle;

/// `session-meta-title` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionMetaTitlePluginError {
    #[error("session-meta-title resource registration failed")]
    Resource(#[from] ResourceError),
    #[error("session-meta-title dependency unavailable")]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
}

/// `session-meta-title` 插件的 Cordis 入口。
pub struct SessionMetaTitlePlugin;

impl Plugin for SessionMetaTitlePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionMetaTitlePluginError;

    fn name(&self) -> &str {
        SessionMetaTitleService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<SessionMetaService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let title = SessionMetaTitle::new(ctx.service_snapshot::<SessionMetaService>()?);
        mount_pre_write_gate(&ctx, &title)?;
        // TODO(agentloop): 轮次开始驱动标题生成；链路与依赖见模块文档「待接入」。
        ctx.provide(Arc::new(SessionMetaTitleService {
            api: Box::new(title),
        }))?;
        Ok(())
    }
}

/// 把 AI 标题门控挂到 `session.meta.change.pre` waterfall：放行交给 `next`，拦截直接短路。
fn mount_pre_write_gate(
    ctx: &PluginRunContext,
    title: &SessionMetaTitle,
) -> Result<(), ResourceError> {
    let guarded = title.clone();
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
