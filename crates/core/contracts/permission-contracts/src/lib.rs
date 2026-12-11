//! 权限与审批插件对外发布的共享契约：权限通知事件、按会话切换和查询权限模式的端口，
//! 按会话统计待审批请求数量的查询端口与服务槽，以及询问归属的继承树路由规则。
//!
//! 权限插件实现模式端口并发布 [`SessionPermissionModeSwitchService`] 和
//! [`SessionPermissionModeQueryService`]；审批插件实现 [`CountPendingPermissionAsks`]
//! 并发布 [`PendingPermissionAsksService`]。其他插件只依赖本 crate，经 Cordis 服务引用调用，
//! 不依赖权限或审批插件的实现。

pub mod events;
pub mod inheritance_tree;
pub mod pending_asks;

pub use inheritance_tree::subagent_root_agent_id;
pub use pending_asks::{
    CountPendingPermissionAsks, PendingAsksError, PendingPermissionAsksService,
};

use cordis_plugin_sdk::Service;
use std::{future::Future, pin::Pin, sync::Arc};

/// 端口方法的返回 Future。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 一次切换会话权限模式的请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModeSwitch {
    /// 被切换的会话。
    pub session: String,
    /// 目标模式 ID。
    pub mode: String,
}

/// 切换失败的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionModeSwitchError {
    /// 目标模式不能用于这个会话；载荷是供调用方记录的原因。
    Rejected(String),
}

/// 按会话切换权限模式的端口，返回切换后实际生效的模式 ID。
pub trait SwitchSessionPermissionMode: Send + Sync {
    /// 切换会话的权限模式。
    fn switch_session_permission_mode<'a>(
        &'a self,
        switch: SessionModeSwitch,
    ) -> BoxFuture<'a, Result<String, SessionModeSwitchError>>;
}

/// 按会话查询权限模式的端口，返回会话当前生效的模式 ID。
pub trait QuerySessionPermissionMode: Send + Sync {
    /// 查询会话的权限模式。
    fn get_session_permission_mode<'a>(
        &'a self,
        session_id: String,
    ) -> BoxFuture<'a, Result<String, SessionModeQueryError>>;
}

/// 查询失败的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionModeQueryError {
    /// 会话的权限状态目前读不出来；载荷是供调用方记录的原因。
    Unavailable(String),
}

/// 权限插件发布的切换服务槽。
pub struct SessionPermissionModeSwitchService(Arc<dyn SwitchSessionPermissionMode>);

impl SessionPermissionModeSwitchService {
    /// 用权限插件的端口实现构造服务。
    pub fn new(backend: Arc<dyn SwitchSessionPermissionMode>) -> Self {
        Self(backend)
    }
}

impl Service for SessionPermissionModeSwitchService {
    const NAME: &'static str = "codeagent.permission.session_mode";
}

impl SwitchSessionPermissionMode for SessionPermissionModeSwitchService {
    fn switch_session_permission_mode<'a>(
        &'a self,
        switch: SessionModeSwitch,
    ) -> BoxFuture<'a, Result<String, SessionModeSwitchError>> {
        self.0.switch_session_permission_mode(switch)
    }
}

/// 权限插件发布的查询服务槽。
pub struct SessionPermissionModeQueryService(Arc<dyn QuerySessionPermissionMode>);

impl SessionPermissionModeQueryService {
    /// 用权限插件的端口实现构造服务。
    pub fn new(backend: Arc<dyn QuerySessionPermissionMode>) -> Self {
        Self(backend)
    }
}

impl Service for SessionPermissionModeQueryService {
    const NAME: &'static str = "codeagent.permission.session_mode.query";
}

impl QuerySessionPermissionMode for SessionPermissionModeQueryService {
    fn get_session_permission_mode<'a>(
        &'a self,
        session_id: String,
    ) -> BoxFuture<'a, Result<String, SessionModeQueryError>> {
        self.0.get_session_permission_mode(session_id)
    }
}
