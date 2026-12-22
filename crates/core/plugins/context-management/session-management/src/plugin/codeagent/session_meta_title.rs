//! `session-meta-title` 的 Cordis 适配入口：把 `SessionMetaTitle` 绑定进
//! `SessionMetaTitleService`，接入选模服务与模型目录，订阅 `session-management/session-meta/create` 按创建请求里的 `title`
//! 设置标题，订阅 `agent-runtime/loop.stage` 的 `TurnStart` 触发标题生成，并把 AI 标题门控挂到
//! `pre/session-meta-change` waterfall 上。
//!
//! 服务类型与事件由共享契约层定义，本 crate 只负责生命周期：`prepare` → `inject` 声明
//! `SessionMetaService`、`SessionService` 依赖与可选的 `ModelSelector` / `LlmRuntime` → `apply` 订阅事件与门控并
//! 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionMetaTitleService::NAME` 解析。
//!
//! 触发事件由 agent-runtime 的 Loop 发布：监听器只认 `TurnStart` 阶段，描述取自会话消息视图
//! （`SessionService`）。同一会话同时只允许一次生成：监听器在起任务之前领取
//! [`SessionMetaTitle::try_begin_generation`] 的独占凭证，已有生成在途时直接跳过。生成要等
//! 模型回复，因此放进本插件代次拥有的后台任务，发布方不等它；插件退役时任务随代次取消，
//! 进行中的生成不会在退役后落盘。
//!
//! 订阅约定：`pre/session-meta-change` 是 waterfall，用 `Listener::around` 订阅——放行时把
//! 载荷交给 `next`，拦截时直接短路成 `MetaChangeDecision::Reject`。
//!
//! 选模服务与模型目录都是可选依赖：`ModelSelector`（`codeagent.model.selection`）解析小模型，
//! `LlmRuntime`（`codeagent.model.catalog`）把模型解析成可调用的 Provider；任一缺席时插件照常
//! 激活，只是 `generate_title` 不生成标题。两者都在 `apply` 里用 `ctx.get` 解析一次；发布、退役或
//! 重新发布时 Cordis 会重启本插件，新代次按当时的服务重新装配。
//!
//! # 取消
//!
//! `LoopStageNotification` 暂不带本轮取消令牌：生成先使用独立令牌，接入 Run 取消后改为随
//! 轮次中止（与 `compact-auto` 的处理一致）。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::service::SessionMetaTitleService;
use context_management_contracts::session::service::session_meta::{
    SessionMetaChangePreEvent, SessionMetaCreateEvent,
};
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionDeletedEvent, SessionMetaService, SessionService,
};
use context_management_contracts::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaCreatePayload,
};
use cordis_plugin_sdk::{
    Context, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    Service,
};
use core_contracts::CancellationToken;
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;

use crate::codeagent::context_recap::WorkspaceGlobalLanguage;
use crate::codeagent::event_envelope::unpack;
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
        // 消息视图用来生成标题。模型目录与选模服务都是可选依赖：缺席时插件照常激活，只是
        // 不生成 AI 标题（小模型经 `ModelSelection` 解析，目录负责解析出可调用的 Provider）。
        InjectSpec::none()
            .require::<SessionMetaService>()
            .require::<SessionService>()
            .optional::<LlmRuntime>()
            .optional::<ModelSelector>()
            .optional::<SettingsProvider>()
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
        let title = match selector_snapshot(ctx.context()) {
            Some(selector) => title.with_model_selector(selector),
            None => title,
        };
        let session = ctx.service_snapshot::<SessionService>()?;
        // 配置服务在场时按会话 cwd 读全局偏好语言 `language`，标题按该语言生成；缺席时沿用
        // 用户消息的语言。
        let title = match ctx.service_snapshot::<SettingsProvider>() {
            Ok(provider) => title.with_global_language_gate(Arc::new(
                WorkspaceGlobalLanguage::new((*provider).clone(), Arc::clone(&session)),
            )),
            Err(_) => {
                agent_telemetry::event!(Debug, "session_meta_title_settings_unavailable");
                tracing::debug!(
                    target: LOG_TARGET,
                    { "error.type" = "settings_read" },
                    "session_meta_title_settings_unavailable"
                );
                title
            }
        };
        mount_create_title(&ctx, &title)?;
        mount_turn_start_generation(&ctx, title.clone(), session)?;
        mount_pre_write_gate(&ctx, &title)?;
        mount_session_cleanup(&ctx, &title)?;
        ctx.provide(Arc::new(SessionMetaTitleService {
            api: Box::new(title),
        }))?;
        Ok(())
    }
}

/// 会话关闭或删除后丢弃标题生成的失败退避记录。
fn mount_session_cleanup(
    ctx: &PluginRunContext,
    title: &SessionMetaTitle,
) -> Result<(), ResourceError> {
    let closed = title.clone();
    ctx.on(
        Listener::<SessionClosedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let title = closed.clone();
            async move {
                title.forget_session(&session_id);
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    let deleted = title.clone();
    ctx.on(
        Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let title = deleted.clone();
            async move {
                title.forget_session(&session_id);
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

/// 用 `ctx.get` 取当前发布的模型目录，目录缺席时返回 `None`。
///
/// `get` 返回的引用只在调用期间借用服务，这里取出同一份发布的 `Arc` 句柄交给生成逻辑。
fn catalog_snapshot(context: &Context) -> Option<Arc<LlmRuntime>> {
    let catalog = context.get::<LlmRuntime>().ok()?;
    Some(Arc::clone(catalog.trace(context.clone()).original()))
}

/// 用 `ctx.get` 取当前发布的选模服务，缺席时返回 `None`。
fn selector_snapshot(context: &Context) -> Option<Arc<ModelSelector>> {
    let selector = context.get::<ModelSelector>().ok()?;
    Some(Arc::clone(selector.trace(context.clone()).original()))
}

/// 订阅 `session-management/session-meta/create`：创建请求里带有 `title` 时把它写成会话的自定义标题。
///
/// 写入在监听器里完成，发布 `session-management/session/created` 的一方不等它。
fn mount_create_title(
    ctx: &PluginRunContext,
    title: &SessionMetaTitle,
) -> Result<(), ResourceError> {
    let title = title.clone();
    ctx.on(Listener::<SessionMetaCreateEvent>::new(
        move |_, envelope: EventEnvelope<MetaCreatePayload>| {
            let (session_id, payload) = unpack(envelope);
            let title = title.clone();
            async move {
                if title
                    .on_session_created(&session_id, &payload.params)
                    .await
                    .is_err()
                {
                    agent_telemetry::event!(
                        Warn,
                        "session_meta_title_create_failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        "error.type" = "metadata_write",
                        "session_meta_title_create_failed"
                    );
                }
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 订阅 `agent-runtime/loop.stage`：每次轮次开始（`TurnStart`）都尝试生成标题，已有标题时由
/// 门控跳过，同一会话已有生成在途时直接跳过本次触发。
///
/// 生成放进本插件代次拥有的任务：发布方不等模型，插件退役时任务随代次取消。
fn mount_turn_start_generation(
    ctx: &PluginRunContext,
    title: SessionMetaTitle,
    session: Arc<SessionService>,
) -> Result<(), ResourceError> {
    let owner = ctx.clone();
    ctx.on(Listener::<LoopStageEvent>::observer(
        move |_, envelope: EventEnvelope<LoopStageNotification>| {
            let owner = owner.clone();
            let title = title.clone();
            let session = Arc::clone(&session);
            async move {
                start_generation(&owner, title, &session, envelope.properties);
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 为一次轮次开始启动后台标题生成。
fn start_generation(
    owner: &PluginRunContext,
    title: SessionMetaTitle,
    session: &SessionService,
    payload: LoopStageNotification,
) {
    if payload.stage != LoopStage::TurnStart {
        return;
    }
    let session_id = payload.session_id;
    // 单飞：在起任务之前领取本会话的生成凭证；已有生成在途时不再触发。
    let Some(claim) = title.try_begin_generation(&session_id) else {
        return;
    };
    let messages = match session.api.get_session_messages(&session_id, None) {
        Ok(view) => view.messages,
        Err(error) => {
            agent_telemetry::event!(
                Debug,
                "session_meta_title_messages_unavailable",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = crate::diagnostics::session_error_type(&error),
                "session_meta_title_messages_unavailable"
            );
            return;
        }
    };
    let generation = {
        let session_id = session_id.clone();
        // `LoopStageNotification` 不带本轮取消令牌，这里用独立令牌：标题是会话级的，本轮之后
        // 被取消不影响已经落盘的对话内容，生成完成仍有意义；调用期间收到取消时中止模型调用，
        // 回复到达后再复查一次取消状态，避免在取消后固化候选。
        let signal = CancellationToken::new();
        async move {
            title
                .on_turn_started(&session_id, &messages, &signal, claim)
                .await
        }
    };
    if owner.spawn_task(generation).is_err() {
        agent_telemetry::event!(
            Debug,
            "session_meta_title_generation_not_started",
            session_id = session_id.as_str(),
        );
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
