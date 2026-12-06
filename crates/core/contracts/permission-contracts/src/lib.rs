//! 权限插件对外发布的共享契约：会话权限模式切换的端口与服务槽。
//!
//! 权限插件实现端口并发布 [`SessionPermissionModeSwitchService`]；其他插件只依赖本 crate，
//! 经 Cordis 服务引用调用，不依赖权限插件的实现。

use cordis_plugin_sdk::Service;
use std::{future::Future, pin::Pin, sync::Arc};

/// 端口方法的返回 Future。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 一次切换会话权限模式的请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModeSwitch {
    /// 发起切换的主体。
    pub subject: String,
    /// 请求所属的工作区。
    pub workspace: Option<String>,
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

/// 权限插件发布的服务槽。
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
