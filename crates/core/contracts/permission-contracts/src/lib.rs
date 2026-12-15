//! 权限与审批插件对外发布的共享契约：权限通知事件、按会话切换和查询权限模式的端口，
//! 按会话统计待审批请求数量的查询端口与服务槽，以及询问归属的继承树路由规则。
//!
//! 权限插件实现模式端口并发布 [`SessionPermissionModeSwitchService`] 和
//! [`SessionPermissionModeQueryService`]；审批插件实现 [`CountPendingPermissionAsks`]
//! 并发布 [`PendingPermissionAsksService`]。其他插件只依赖本 crate，经 Cordis 服务引用调用，
//! 不依赖权限或审批插件的实现。

pub mod directory_scope;
pub mod events;
pub mod inheritance_tree;
pub mod pending_asks;

pub use events::permission_routing_session_id;
pub use inheritance_tree::subagent_root_agent_id;
pub use pending_asks::{
    CountPendingPermissionAsks, PendingAsksError, PendingPermissionAsksService,
};

use cordis_plugin_sdk::{Context, Service};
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

/// 会话当前生效的权限模式在会话元数据里的字段名。
///
/// 权限插件以写入方 `codeagent.permission` 保存它，在首次建立会话的权限记录和每次切换时更新。
/// 会话接口据此在会话对象上给出 `permission_mode`，不需要向权限插件查询。
pub const PERMISSION_MODE_META_NAME: &str = "permission_mode";

/// 经当前代次的服务读取会话当前生效的权限模式。
///
/// 权限插件没有挂载、调用失败或返回空模式名时为 `None`；响应里是否省略字段由调用方决定。
pub async fn query_session_permission_mode(
    context: &Context,
    session_id: String,
) -> Option<String> {
    let service = context.get::<SessionPermissionModeQueryService>().ok()?;
    let mode = service
        .call_async(
            |service, _| async move { service.get_session_permission_mode(session_id).await },
        )
        .await
        .ok()?
        .ok()?;
    (!mode.trim().is_empty()).then_some(mode)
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

/// 应用 hook `updatedPermissions` 的失败原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionUpdatesError {
    /// 该更新类型/来源暂不支持（如 replaceRules、directories、持久化 setMode）。
    Unsupported(String),
    /// 写入失败。
    Failed(String),
}

/// 应用声明式 hook `updatedPermissions` 的共享端口：JSON 入参，permission 内部路由到
/// 规则编辑（持久化/session）与会话模式切换。其他插件只依赖本 crate，不依赖权限插件实现。
pub trait ApplyPermissionUpdates: Send + Sync {
    /// 按 destination/type 应用一批更新；失败只返回原因，由调用方记诊断，不阻断本次 allow。
    fn apply_permission_updates<'a>(
        &'a self,
        session_id: &'a str,
        cwd: &'a str,
        updates: &'a serde_json::Value,
    ) -> BoxFuture<'a, Result<(), PermissionUpdatesError>>;
}

/// [`ApplyPermissionUpdates`] 的服务槽。
pub struct PermissionUpdatesApplierService(Arc<dyn ApplyPermissionUpdates>);

impl PermissionUpdatesApplierService {
    /// 包装权限插件的应用实现。
    pub fn new(backend: Arc<dyn ApplyPermissionUpdates>) -> Self {
        Self(backend)
    }
}

impl Service for PermissionUpdatesApplierService {
    const NAME: &'static str = "codeagent.permission.updates-applier";
}

impl ApplyPermissionUpdates for PermissionUpdatesApplierService {
    fn apply_permission_updates<'a>(
        &'a self,
        session_id: &'a str,
        cwd: &'a str,
        updates: &'a serde_json::Value,
    ) -> BoxFuture<'a, Result<(), PermissionUpdatesError>> {
        self.0.apply_permission_updates(session_id, cwd, updates)
    }
}

/// 一次运行级规则的登记请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunPermissionRules {
    /// 规则所属的会话。
    pub session: String,
    /// 规则所属的运行；运行结束后规则失效。
    pub run: String,
    /// 允许规则，写法与配置文件里的规则相同，例如 `Read` 或 `Bash(kubectl get pods:*)`。
    pub allow: Vec<String>,
    /// 拒绝规则，写法同上。
    pub deny: Vec<String>,
}

/// 运行级规则登记的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRulesReceipt {
    /// 成功登记的规则条数。
    pub applied: usize,
    /// 因写法无效而跳过的条数。
    pub skipped: usize,
}

/// 登记运行级规则的失败原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunRulesError {
    /// 会话或运行标识为空。
    InvalidRequest(String),
    /// 规则存储不可用。
    Unavailable(String),
}

/// 向某次运行登记权限规则的端口。规则来源固定为 `Command`，只对这次运行内的工具调用生效，
/// 运行结束后由权限插件删除；登记方不需要也不能在运行结束后自己清理。
pub trait ApplyRunPermissionRules: Send + Sync {
    /// 登记一批规则。写法无效的条目被跳过，其余条目照常登记；返回两者的条数。
    fn apply_run_permission_rules<'a>(
        &'a self,
        rules: RunPermissionRules,
    ) -> BoxFuture<'a, Result<RunRulesReceipt, RunRulesError>>;
}

/// 登记运行级规则的 Cordis 服务槽。
pub struct RunPermissionRulesService(Arc<dyn ApplyRunPermissionRules>);

impl RunPermissionRulesService {
    /// 用权限插件的端口实现构造服务。
    pub fn new(backend: Arc<dyn ApplyRunPermissionRules>) -> Self {
        Self(backend)
    }
}

impl Service for RunPermissionRulesService {
    const NAME: &'static str = "codeagent.permission.run-rules";
}

impl ApplyRunPermissionRules for RunPermissionRulesService {
    fn apply_run_permission_rules<'a>(
        &'a self,
        rules: RunPermissionRules,
    ) -> BoxFuture<'a, Result<RunRulesReceipt, RunRulesError>> {
        self.0.apply_run_permission_rules(rules)
    }
}
