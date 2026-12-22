//! `session-meta-cwd` 的 Cordis 适配入口：把 [`SessionMetaCwd`] 绑定进 `SessionMetaCwdService` 并
//! 发布到运行代次。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明 `SessionService` / `TranscriptService` /
//! `SessionMetaService` 依赖 → `apply` 订阅创建钩子与 `session-management/message/created` 并提供
//! 服务实例；调用方只依赖契约层即可按 `SessionMetaCwdService::NAME` 解析。
//!
//! 工作目录记录的两个写入时机：
//! - `session-management/session-meta/create`（由 `session-management/session/created` 触发，只有新建会话才会发布）：把会话当前的工作
//!   目录写入 session-meta（待落盘时由 transcript 内存缓冲，不制造会话文件）；
//! - `session-management/message/created`：会话落盘后的第一条消息按值比对确认记录存在（值没变什么都不写）。
//!
//! `cd` 成功后同样写入新目录；待落盘时由 transcript 内存缓冲，随首条 user 消息落盘。
//!
//! 事件出口：`cd` 完成后经 Cordis 事件总线适配层用 `ctx.emit::<SessionCwdChangeEvent>` 发布
//! `session-management/session/cwd_change`；它只陈述"会话的工作目录已切换"，不针对任何消费方，由需要响应的插件自行
//! 订阅并完成各自的后续动作。订阅方失败只记 warn，不影响 `cd` 的结果（目录已切换完成）。
//!
//! 事件作用域：`cd` 成功后按新目录改绑会话的作用域（[`CwdScopeSwitch`] 的生产实现读宿主的
//! `EventScopeRegistry`）。作用域在会话登记时由会话所有者绑定在真实工作目录上，worktree 的临时
//! 切换不改绑；注册表拒绝同代次内的隐式改绑，因此这里先释放原绑定、再以同代次绑定到新目录，
//! 绑定失败时恢复原工作区并向上返回错误，由业务层回滚目录、转录与元数据后让 `cd` 失败。
//!
//! 信任读写：目标目录的信任判定与登记由宿主经
//! [`DirectoryTrust`](crate::codeagent::workspace_trust::DirectoryTrust) 端口注入（配置里携带，
//! `None` 表示宿主不提供，按未受信任处理）。
//!
//! 锁回收：订阅 `session-management/session/next/deleted`，会话删除后回收它的串行锁槽位。
//!
//! 信任读写：目标目录的信任判定与登记取自 `workspace_management` 发布的 `WorkspaceService`（可选
//! 依赖，缺席时按未受信任处理且无法登记信任）；业务层经
//! [`DirectoryTrust`](crate::codeagent::workspace_trust::DirectoryTrust) 端口使用它。
//!
//! # 装配路径
//!
//! 宿主（bootstrap）按 `SessionMetaCwdService::NAME` 挂载
//! `codeagent_plugin_session_management::plugin::codeagent::session_meta_cwd::SessionMetaCwdPlugin`。

use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;

use codeagent_plugin_workspace_management::WorkspaceService;
use context_management_contracts::session::service::session_meta::SessionMetaCreateEvent;
use context_management_contracts::session::service::session_meta_cwd::events::{
    SessionCwdChangeEvent, SessionCwdChangeSyncEvent,
};
use context_management_contracts::session::service::{
    MessageCreatedEvent, SessionClosedEvent, SessionDeletedEvent, SessionMetaCwdService,
    SessionMetaService, SessionService,
};
use context_management_contracts::session::session::MessageCreatedPayload;
use context_management_contracts::session::session_meta::MetaCreatePayload;
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::session::{SessionClosedPayload, SessionDeletedPayload};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{BoxFuture, EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Listener, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use core_contracts::SessionId;
use core_runtime_services::event_scopes::{EventScopeRegistry, EventScopesService};

use crate::codeagent::event_envelope::envelope_for;
use crate::codeagent::session_meta_cwd::{
    CwdEventSink, CwdScopeSwitch, SessionMetaCwd, SystemClock,
};
use crate::codeagent::workspace_trust::DirectoryTrust;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta_cwd";

/// `session-meta-cwd` 的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionMetaCwdPluginError {
    /// `inject` 声明的必需依赖（会话、转录、会话元数据服务）在当前代次取不到。
    #[error("session-meta-cwd dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    /// 创建钩子的订阅或服务实例的登记失败。
    #[error("session-meta-cwd resource registration failed")]
    Resource(#[from] ResourceError),
}

/// `session-meta-cwd` 的 Cordis 入口。
pub struct SessionMetaCwdPlugin;

impl Plugin for SessionMetaCwdPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionMetaCwdPluginError;

    fn name(&self) -> &str {
        SessionMetaCwdService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 会话工作目录经 session 读写、转录迁移经 transcript、元数据记录经 session-meta，都不可缺席。
        // 信任判定由 workspace_management 提供；它缺席时按未受
        // 信任处理，插件不因此不激活。
        InjectSpec::none()
            .require::<SessionService>()
            .require::<TranscriptService>()
            .require::<SessionMetaService>()
            .optional::<WorkspaceService>()
            .optional::<EventScopesService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = ctx.service_snapshot::<SessionService>()?;
        let transcript = ctx.service_snapshot::<TranscriptService>()?;
        let meta = ctx.service_snapshot::<SessionMetaService>()?;
        let trust = ctx
            .service_snapshot::<WorkspaceService>()
            .ok()
            .map(|workspace| workspace as Arc<dyn DirectoryTrust>);
        let scopes = ctx
            .get::<EventScopesService>()
            .ok()
            .and_then(|service| service.call(|service, _| service.0.clone()).ok());
        let cwd = SessionMetaCwd::new(
            session,
            transcript,
            meta,
            Arc::new(CordisCwdEventSink {
                ctx: ctx.context().clone(),
            }),
            Arc::new(SystemClock),
        )
        .with_directory_trust(trust)
        .with_scope_switch(Some(
            Arc::new(CordisScopeSwitch { scopes }) as Arc<dyn CwdScopeSwitch>
        ));
        // 新建会话时把工作目录写入 session-meta。写入在监听器里完成，发布 `session-management/session/created` 的一方
        // 不等它。
        let created = cwd.clone();
        ctx.on(Listener::<SessionMetaCreateEvent>::new(
            move |_ctx, envelope: EventEnvelope<MetaCreatePayload>| {
                let created = created.clone();
                async move {
                    created.on_session_created(&envelope.session_id()).await;
                    Ok(())
                }
            },
        ))?;
        // 会话落盘后的第一条消息按值比对确认 cwd 记录存在（值没变什么都不写）。
        let materialized = cwd.clone();
        ctx.on(Listener::<MessageCreatedEvent>::new(
            move |_ctx, envelope: EventEnvelope<MessageCreatedPayload>| {
                let materialized = materialized.clone();
                async move {
                    materialized
                        .on_session_message(&envelope.session_id())
                        .await;
                    Ok(())
                }
            },
        ))?;
        // 会话删除后回收它的串行锁槽位：锁表不随会话数无限增长。
        let reclaim = cwd.clone();
        ctx.on(Listener::<SessionDeletedEvent>::new(
            move |_ctx, envelope: EventEnvelope<SessionDeletedPayload>| {
                let reclaim = reclaim.clone();
                async move {
                    reclaim.forget_session(&envelope.session_id());
                    Ok(())
                }
            },
        ))?;
        // 会话正常关闭同样回收锁槽位；对未打开的会话删除仍由上面的 deleted 监听兜底。
        let closed = cwd.clone();
        ctx.on(Listener::<SessionClosedEvent>::new(
            move |_ctx, envelope: EventEnvelope<SessionClosedPayload>| {
                let closed = closed.clone();
                async move {
                    closed.forget_session(&envelope.session_id());
                    Ok(())
                }
            },
        ))?;
        ctx.provide(Arc::new(SessionMetaCwdService { api: Box::new(cwd) }))?;
        Ok(())
    }
}

/// 把 `cd` 完成事件转发到 Cordis 事件总线；订阅方失败只记 warn，不外溢到业务逻辑。
struct CordisCwdEventSink {
    ctx: Context,
}

/// 把 `cd` 后的作用域改绑落到宿主的事件作用域注册表；宿主没有注册表时什么都不做。
struct CordisScopeSwitch {
    scopes: Option<Arc<dyn EventScopeRegistry>>,
}

impl CwdScopeSwitch for CordisScopeSwitch {
    fn switch_workspace(&self, session_id: &SessionId, directory: &Path) -> Result<(), String> {
        let Some(scopes) = &self.scopes else {
            return Ok(());
        };
        let session = session_id.as_str();
        // 加载会话当前绑定的作用域取代次：改绑必须保持代次，注册表拒绝同代次内的隐式改绑，
        // 所以先释放原绑定，再以同一代次绑定到新目录。
        let Some(binding) = scopes.session(session) else {
            // 会话还没有绑定（没有传输适配器，或登记时绑定失败）：没有作用域可改绑。
            return Ok(());
        };
        let Some(generation) = binding.origin().session_generation else {
            return Ok(());
        };
        let previous = binding.origin().workspace.clone();
        // 改绑保持可见性：静默会话 `cd` 之后仍然静默。
        let visibility = binding.visibility();
        scopes.release_session(session, generation);
        if let Err(error) = scopes.bind_session(
            session,
            &directory.to_string_lossy(),
            generation,
            visibility,
        ) {
            let Some(previous) = previous.as_deref() else {
                return Err(format!(
                    "session workspace rebind failed and the original workspace is unknown: {error}"
                ));
            };
            if let Err(restore_error) =
                scopes.bind_session(session, previous, generation, visibility)
            {
                agent_telemetry::event!(
                    Warn,
                    "session_cwd_scope_restore_failed",
                    session_id = session,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session,
                    "error.type" = "workspace_restore",
                    "session_cwd_scope_restore_failed"
                );
                return Err(format!(
                    "session workspace rebind failed ({error}) and the original workspace could not be restored ({restore_error})"
                ));
            }
            return Err(error);
        }
        Ok(())
    }
}

impl CwdEventSink for CordisCwdEventSink {
    fn directory_changed(&self, session_id: &SessionId, payload: SessionCwdChangePayload) {
        if let Err(_publish) = self
            .ctx
            .emit::<SessionCwdChangeEvent>(envelope_for::<SessionCwdChangeEvent, _>(
                session_id, payload,
            ))
        {
            agent_telemetry::event!(Warn, "session_cwd_event_emit_failed");
            tracing::warn!(
                target: LOG_TARGET,
                event = SessionCwdChangeEvent::NAME,
                "error.type" = "publish",
                "session_cwd_event_emit_failed"
            );
        }
    }

    fn directory_changed_sync<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionCwdChangePayload,
    ) -> BoxFuture<'a, ()> {
        let envelope = envelope_for::<SessionCwdChangeSyncEvent, _>(session_id, payload);
        Box::pin(async move {
            if let Err(_publish) = self
                .ctx
                .parallel::<SessionCwdChangeSyncEvent>(envelope)
                .await
            {
                agent_telemetry::event!(Warn, "session_cwd_sync_event_emit_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    event = SessionCwdChangeSyncEvent::NAME,
                    "error.type" = "publish",
                    "session_cwd_sync_event_emit_failed"
                );
            }
        })
    }
}
