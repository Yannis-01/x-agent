//! `session-meta-gitbranch` 的 Cordis 适配入口：把 [`SessionMetaGitBranch`] 接到会话元数据上。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` 生成运行输入 → `inject`
//! 声明 `SessionMetaService` / `SessionService` 依赖（`GitService` 可选）→
//! `apply` 订阅分支可能变化的时点。
//!
//! 订阅约定：
//! - `session-management/session-meta/create`：新建会话时按会话当前工作目录探测一次；
//! - `session-management/session/state-restored`：会话恢复（进程重启后重新打开）时按恢复的工作目录刷新一次，
//!   停摆期间换过的分支不会一直留在元数据里；
//! - `session-management/session/cwd_change_sync`：`cd` 或 Worktree 切换成功后按新目录同步重新探测，
//!   发布方等待监听完成后才返回；
//! - `session-management/session/worktree_enter`：进入隔离 Worktree 时分支由 Worktree 记录直接给出；
//! - `session-management/session/worktree_exit`：退出后按切回的原始目录重新探测。
//! - `session-management/message/created`：会话落盘后的第一条消息按值比对补写分支（通常已在
//!   内存 transcript 中缓存并随首条 user 消息落盘，这里只处理缺失值）。
//!
//! 监听器里的失败都不外溢：调用方的会话创建、`cd` 与 Worktree 切换都不等待、也不因它失败。
//!
//! # 装配路径
//!
//! 宿主（bootstrap）按 `session-meta-gitbranch` 挂载
//! `codeagent_plugin_session_management::plugin::codeagent::session_meta_gitbranch::SessionMetaGitBranchPlugin`。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::session_meta::SessionMetaCreateEvent;
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeSyncEvent;
use context_management_contracts::session::service::{
    MessageCreatedEvent, SessionClosedEvent, SessionDeletedEvent, SessionMetaService,
    SessionService, SessionStateRestoredEvent, SessionWorktreeEnterEvent, SessionWorktreeExitEvent,
};
use context_management_contracts::session::session::{
    MessageCreatedPayload, SessionStateRestoredPayload,
};
use context_management_contracts::session::session_meta::MetaCreatePayload;
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::session::session_meta_gitbranch::GIT_BRANCH_PLUGIN_NAME;
use context_management_contracts::session::session_worktree::{
    SessionWorktreeEnterPayload, SessionWorktreeExitPayload,
};
use context_management_contracts::session::{SessionClosedPayload, SessionDeletedPayload};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    ServiceLookupError,
};
use git_contracts::GitService;

use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session_meta_gitbranch::SessionMetaGitBranch;

/// `session-meta-gitbranch` 的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionMetaGitBranchPluginError {
    /// `inject` 声明的必需依赖（会话、会话元数据服务）在当前代次取不到。
    #[error("session-meta-gitbranch dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    /// 事件订阅的登记失败。
    #[error("session-meta-gitbranch resource registration failed")]
    Resource(#[from] ResourceError),
}

/// `session-meta-gitbranch` 的 Cordis 入口。
pub struct SessionMetaGitBranchPlugin;

impl Plugin for SessionMetaGitBranchPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionMetaGitBranchPluginError;

    fn name(&self) -> &str {
        GIT_BRANCH_PLUGIN_NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 会话目录经会话服务读取、分支事实经 session-meta 写入，都不可缺席。git 服务缺席时
        // 插件照常激活，只是不探测、不写值（见组件文档）。
        InjectSpec::none()
            .require::<SessionMetaService>()
            .require::<SessionService>()
            .optional::<GitService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let meta = ctx.service_snapshot::<SessionMetaService>()?;
        let sessions = ctx.service_snapshot::<SessionService>()?;
        let git = ctx.service_snapshot::<GitService>().ok();
        let branch = SessionMetaGitBranch::new(meta, git);
        mount_session_created(&ctx, &branch, &sessions)?;
        mount_session_restored(&ctx, &branch, &sessions)?;
        mount_directory_changes(&ctx, &branch)?;
        mount_worktree_changes(&ctx, &branch)?;
        mount_first_message(&ctx, &branch, &sessions)?;
        mount_session_deleted(&ctx, &branch)?;
        Ok(())
    }
}

/// 新建会话：按会话当前工作目录探测一次。
fn mount_session_created(
    ctx: &PluginRunContext,
    branch: &SessionMetaGitBranch,
    sessions: &Arc<SessionService>,
) -> Result<(), ResourceError> {
    let branch = branch.clone();
    let sessions = Arc::clone(sessions);
    ctx.on(Listener::<SessionMetaCreateEvent>::new(
        move |_ctx, envelope: EventEnvelope<MetaCreatePayload>| {
            let branch = branch.clone();
            let sessions = Arc::clone(&sessions);
            async move {
                let (session_id, _) = unpack(envelope);
                // 会话只带工作区标识时读不到目录：没有可探测的目录就不写。
                if let Ok(directory) = sessions.api.get_cwd(&session_id) {
                    branch.refresh(&session_id, &directory).await;
                }
                Ok(())
            }
        },
    ))
    .map(|_| ())
}

/// 会话落盘后的第一条消息：按值比对确认分支元数据存在（通常已随内存 transcript 落盘）。
///
/// 只在还没有分支记录时探测（[`SessionMetaGitBranch::refresh_if_absent`]），因此后续消息只多一次
/// 内存投影读，不会每轮跑一次 git 探测。
fn mount_first_message(
    ctx: &PluginRunContext,
    branch: &SessionMetaGitBranch,
    sessions: &Arc<SessionService>,
) -> Result<(), ResourceError> {
    let branch = branch.clone();
    let sessions = Arc::clone(sessions);
    ctx.on(Listener::<MessageCreatedEvent>::new(
        move |_ctx, envelope: EventEnvelope<MessageCreatedPayload>| {
            let branch = branch.clone();
            let sessions = Arc::clone(&sessions);
            async move {
                let (session_id, _) = unpack(envelope);
                // 会话只带工作区标识时读不到目录：没有可探测的目录就不写。
                if let Ok(directory) = sessions.api.get_cwd(&session_id) {
                    branch.refresh_if_absent(&session_id, &directory).await;
                }
                Ok(())
            }
        },
    ))
    .map(|_| ())
}

/// 会话恢复：按恢复时的工作目录刷新一次（进程停摆期间分支可能已经换过）。
fn mount_session_restored(
    ctx: &PluginRunContext,
    branch: &SessionMetaGitBranch,
    sessions: &Arc<SessionService>,
) -> Result<(), ResourceError> {
    let branch = branch.clone();
    let sessions = Arc::clone(sessions);
    ctx.on(Listener::<SessionStateRestoredEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionStateRestoredPayload>| {
            let branch = branch.clone();
            let sessions = Arc::clone(&sessions);
            async move {
                let (session_id, payload) = unpack(envelope);
                // 会话恢复可能同时由 Worktree 监听器切换到隔离 Worktree；读取当前运行时目录，
                // 让分支探测与已恢复后的实际目录一致，未切换时回退到恢复载荷里的目录。
                let directory = sessions.api.get_cwd(&session_id).unwrap_or(payload.cwd);
                branch.refresh(&session_id, &directory).await;
                Ok(())
            }
        },
    ))
    .map(|_| ())
}

/// 会话删除后回收它的串行锁槽位：锁表不随会话数无限增长。
fn mount_session_deleted(
    ctx: &PluginRunContext,
    branch: &SessionMetaGitBranch,
) -> Result<(), ResourceError> {
    let deleted_branch = branch.clone();
    ctx.on(Listener::<SessionDeletedEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionDeletedPayload>| {
            let branch = deleted_branch.clone();
            async move {
                branch.forget_session(&envelope.session_id());
                Ok(())
            }
        },
    ))
    .map(|_| ())?;
    let closed_branch = branch.clone();
    ctx.on(Listener::<SessionClosedEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionClosedPayload>| {
            let branch = closed_branch.clone();
            async move {
                branch.forget_session(&envelope.session_id());
                Ok(())
            }
        },
    ))
    .map(|_| ())?;
    Ok(())
}

/// 工作目录切换的同步刷新：按切换后的目录重新探测，发布方会等待完成后才返回。
fn mount_directory_changes(
    ctx: &PluginRunContext,
    branch: &SessionMetaGitBranch,
) -> Result<(), ResourceError> {
    let branch = branch.clone();
    ctx.on(Listener::<SessionCwdChangeSyncEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionCwdChangePayload>| {
            let branch = branch.clone();
            async move {
                let (session_id, payload) = unpack(envelope);
                branch.refresh(&session_id, &payload.directory).await;
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map(|_| ())
}

/// 隔离 Worktree 的进入与退出：进入用 Worktree 记录里的分支，退出按切回的原始目录探测。
fn mount_worktree_changes(
    ctx: &PluginRunContext,
    branch: &SessionMetaGitBranch,
) -> Result<(), ResourceError> {
    let entered = branch.clone();
    ctx.on(Listener::<SessionWorktreeEnterEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionWorktreeEnterPayload>| {
            let entered = entered.clone();
            async move {
                let (session_id, payload) = unpack(envelope);
                entered
                    .record(&session_id, Some(&payload.worktree.worktree_branch))
                    .await;
                Ok(())
            }
        },
    ))?;
    let exited = branch.clone();
    ctx.on(Listener::<SessionWorktreeExitEvent>::new(
        move |_ctx, envelope: EventEnvelope<SessionWorktreeExitPayload>| {
            let exited = exited.clone();
            async move {
                let (session_id, payload) = unpack(envelope);
                exited.refresh(&session_id, &payload.original_cwd).await;
                Ok(())
            }
        },
    ))
    .map(|_| ())
}
