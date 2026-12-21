//! 工具权限豁免登记：工具插件声明自己不经过权限判断，权限插件按登记放行。
//!
//! 默认所有工具都受权限管理；需要豁免的工具在装配时向这里登记。登记键是工具注册时的
//! 来源标识（`ToolSourceId`，装配方给出的可信标签，模型输入改不了它），不是模型可填的
//! 工具名。权限插件发布服务槽并在工具执行前查询；未登记的工具照常进入权限判断。

use cordis_plugin_sdk::Service;
use std::sync::Arc;
use tool_execution_contracts::{ToolName, ToolSourceId};

/// 一次豁免登记的不透明句柄；注销时原样交回。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionExemptRegistration(Arc<()>);

impl PermissionExemptRegistration {
    /// 构造一个新句柄。
    pub fn new() -> Self {
        Self(Arc::new(()))
    }
    /// 用实现方持有的共享身份构造句柄；身份相同的句柄指向同一次登记。
    pub fn from_arc(identity: Arc<()>) -> Self {
        Self(identity)
    }
    /// 句柄的共享身份，供登记表比较两次登记是否同一来源。
    pub fn as_arc(&self) -> &Arc<()> {
        &self.0
    }
}
impl Default for PermissionExemptRegistration {
    fn default() -> Self {
        Self::new()
    }
}

/// 登记权限豁免工具的端口。
pub trait ManagePermissionExemptTools: Send + Sync {
    /// 登记豁免。`tools` 为 `None` 表示该来源下的所有工具豁免；为 `Some` 时只豁免
    /// 列出的工具。重复登记同一来源是幂等的，返回同一来源的既有句柄。
    fn register(
        &self,
        source: ToolSourceId,
        tools: Option<Vec<ToolName>>,
    ) -> PermissionExemptRegistration;
    /// 注销一次登记；句柄无效或已注销时静默忽略。
    fn unregister(&self, registration: &PermissionExemptRegistration);
    /// 这次调用登记的工具是否豁免权限判断。
    fn is_exempt(&self, source: &ToolSourceId, name: &ToolName) -> bool;
}

/// 权限插件发布的豁免登记服务槽。
#[derive(Clone)]
pub struct PermissionExemptToolsService(Arc<dyn ManagePermissionExemptTools>);

impl PermissionExemptToolsService {
    /// 用权限插件的端口实现构造服务。
    pub fn new(backend: Arc<dyn ManagePermissionExemptTools>) -> Self {
        Self(backend)
    }
}

impl Service for PermissionExemptToolsService {
    const NAME: &'static str = "codeagent.permission.exempt_tools";
}

impl ManagePermissionExemptTools for PermissionExemptToolsService {
    fn register(
        &self,
        source: ToolSourceId,
        tools: Option<Vec<ToolName>>,
    ) -> PermissionExemptRegistration {
        self.0.register(source, tools)
    }
    fn unregister(&self, registration: &PermissionExemptRegistration) {
        self.0.unregister(registration)
    }
    fn is_exempt(&self, source: &ToolSourceId, name: &ToolName) -> bool {
        self.0.is_exempt(source, name)
    }
}
