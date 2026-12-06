//! `session-meta-title` 的 Cordis 适配入口：把 `SessionMetaTitle` 绑定进
//! `SessionMetaTitleService`，接入模型目录，订阅 `session-meta/create` 按创建请求里的 `title`
//! 设置标题，订阅 `turn.start` 触发标题生成，并把 AI 标题门控挂到
//! `pre/session-meta-change` waterfall 上。
//!
//! 服务类型与事件由共享契约层定义，本 crate 只负责生命周期：`prepare` → `inject` 声明
//! `SessionMetaService`、`SessionService` 依赖与可选的 `LlmRuntime` → `apply` 订阅事件与门控并
//! 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionMetaTitleService::NAME` 解析。
//!
//! `turn.start` 由 agentloop 发布：监听器只用到载荷里的会话 ID、取消信号和本轮输入，描述
//! 取自会话消息视图（`SessionService`），本轮输入在视图还没有它时补上。生成要等模型回复，
//! 因此放进本插件代次拥有的后台任务，发布方不等它；插件退役时任务随代次取消，进行中的
//! 生成不会在退役后落盘。
//!
//! 订阅约定：`pre/session-meta-change` 是 waterfall，用 `Listener::around` 订阅——放行时把
//! 载荷交给 `next`，拦截时直接短路成 `MetaChangeDecision::Reject`。
//!
//! 模型目录是可选依赖：`LlmRuntime`（`codeagent.model.catalog`，由模型插件发布）缺席时插件
//! 照常激活，只是 `generate_title` 不生成标题。目录在 `apply` 里用 `ctx.get` 解析一次；目录
//! 发布、退役或重新发布时 Cordis 会重启本插件，新代次按当时的目录重新装配。
//!
//! # 待接入（agentloop）
//!
//! 以下链路的契约尚未就位，先保留 TODO，不在此伪造实现：
//!
//! 1. `turn.start` 目前只有契约里的临时定义（`context-management-contracts` 的 `pending_deps`），
//!    agentloop 尚未发布它；agentloop 自己的轮次事件进入契约仓之后，由发布方对齐载荷语义；
//!    设计稿的载荷只有会话 ID，这里的消息视图读取方式届时保持不变。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::pending_deps::{TurnStartEvent, TurnStartPayload};
use context_management_contracts::session::service::SessionMetaTitleService;
use context_management_contracts::session::service::session_meta::{
    SessionMetaChangePreEvent, SessionMetaCreateEvent,
};
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaCreatePayload,
};
use cordis_plugin_sdk::{
    Context, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    Service,
};
use model_access_contracts::services::LlmRuntime;

use crate::codeagent::session_meta_title::SessionMetaTitle;

const LOG_TARGET: &str = "codeagent_session_meta_title";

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
        // 消息视图用来生成标题。模型目录是可选依赖：缺席时插件照常激活，只是不生成 AI 标题。
        InjectSpec::none()
            .require::<SessionMetaService>()
            .require::<SessionService>()
            .optional::<LlmRuntime>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let meta = ctx.service_snapshot::<SessionMetaService>()?;
        let title = match catalog_snapshot(ctx.context()) {
            Some(catalog) => SessionMetaTitle::with_catalog(meta, catalog),
            None => SessionMetaTitle::new(meta),
        };
        let session = ctx.service_snapshot::<SessionService>()?;
        mount_create_title(&ctx, &title)?;
        mount_turn_start_generation(&ctx, title.clone(), session)?;
        mount_pre_write_gate(&ctx, &title)?;
        ctx.provide(Arc::new(SessionMetaTitleService {
            api: Box::new(title),
        }))?;
        Ok(())
    }
}

/// 用 `ctx.get` 取当前发布的模型目录，目录缺席时返回 `None`。
///
/// `get` 返回的引用只在调用期间借用服务，这里取出同一份发布的 `Arc` 句柄交给生成逻辑。
fn catalog_snapshot(context: &Context) -> Option<Arc<LlmRuntime>> {
    let catalog = context.get::<LlmRuntime>().ok()?;
    Some(Arc::clone(catalog.trace(context.clone()).original()))
}

/// 订阅 `session-meta/create`：创建请求里带有 `title` 时把它写成会话的自定义标题。
///
/// 写入在监听器里完成，发布 `session/created` 的一方不等它。
fn mount_create_title(
    ctx: &PluginRunContext,
    title: &SessionMetaTitle,
) -> Result<(), ResourceError> {
    let title = title.clone();
    ctx.on(
        Listener::<SessionMetaCreateEvent>::new(move |_, payload: MetaCreatePayload| {
            let title = title.clone();
            async move {
                if let Err(error) = title
                    .on_session_created(&payload.session_id, &payload.params)
                    .await
                {
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = payload.session_id.as_str(),
                        error = ?error,
                        "session_meta_title_create_failed"
                    );
                }
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

/// 订阅 `turn.start`：每次轮次开始都尝试生成标题，已有标题时由门控跳过。
///
/// 生成放进本插件代次拥有的任务：发布方不等模型，插件退役时任务随代次取消。
fn mount_turn_start_generation(
    ctx: &PluginRunContext,
    title: SessionMetaTitle,
    session: Arc<SessionService>,
) -> Result<(), ResourceError> {
    let owner = ctx.clone();
    ctx.on(
        Listener::<TurnStartEvent>::observer(move |_, payload: TurnStartPayload| {
            let owner = owner.clone();
            let title = title.clone();
            let session = Arc::clone(&session);
            async move {
                start_generation(&owner, title, &session, payload);
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

/// 为一次轮次开始启动后台标题生成。
fn start_generation(
    owner: &PluginRunContext,
    title: SessionMetaTitle,
    session: &SessionService,
    payload: TurnStartPayload,
) {
    let session_id = payload.session_id.clone();
    let messages = match session.api.get_session_messages(&session_id, None) {
        Ok(view) => view.messages,
        Err(error) => {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                error = ?error,
                "session_meta_title_messages_unavailable"
            );
            return;
        }
    };
    let generation = {
        let session_id = session_id.clone();
        let input = payload.input.clone();
        let signal = payload.tool_use_context.cancellation.clone();
        async move {
            title
                .on_turn_started(&session_id, &messages, Some(&input), &signal)
                .await
        }
    };
    if owner.spawn_task(generation).is_err() {
        tracing::debug!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "session_meta_title_generation_not_started"
        );
    }
}

/// 把 AI 标题门控挂到 `pre/session-meta-change` waterfall：放行交给 `next`，拦截直接短路。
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

#[cfg(test)]
#[path = "../../../tests/unit/plugin/codeagent/session_meta_title/tests.rs"]
mod tests;
