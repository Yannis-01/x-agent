//! `execution_plans` 的 Cordis 适配器。
//!
//! 适配层只声明上游依赖与生命周期；goal 的状态迁移、持久化、用量核算、续推判断都在
//! [`crate::goal`] 里。Service 名不是插件身份：逻辑插件身份见 [`crate::DESCRIPTOR`]。
//!
//! 插件需要会话元数据服务（目标保存在会话元数据里）。挂载时它构造 goal 的业务接口，把 Turn
//! 用量核算、续推询问与工具可见性三个监听器登记到 Runtime 的事件上，并把业务接口发布到服务总线上。
//!
//! 另有三个服务是可选的，各自只影响一个入口（设计 9.3.5 节、D-44）：
//!
//! - Agent Runtime 在位时，业务接口可以提交目标的第一条输入；不在位时目标照常保存，只是启动不了
//!   运行。
//! - 斜杠命令注册表在位时登记 `/goal` 命令。
//! - HTTP 服务在位时登记 `POST /api/v2/session/{session_id}/goal`。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionMetaService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, ServiceLookupError};
use skill_command_contracts::SlashCommandRegistryService;

use crate::goal::command::{COMMAND_DESCRIPTION, COMMAND_NAME, GoalCommand};
use crate::goal::continuation::{
    GoalContinuationListener, GoalTurnAccounting, mount_continuation, mount_turn_accounting,
};
use crate::goal::events::goal_update_notifier;
use crate::goal::http;
use crate::goal::service::{GoalService, GoalServiceHandle};
use crate::goal::visibility::mount_visibility;

/// `execution_plans` 插件的装配错误。
///
/// 错误信息是固定的几句话，不带上游错误的原文：上游错误可能含本机路径。
#[derive(Debug)]
pub enum ExecutionPlansPluginError {
    /// 声明的上游服务在装配时不可用。
    Dependency(ServiceLookupError),
    /// 登记监听器、登记代次任务或发布业务接口失败。
    Resource(ResourceError),
    /// `/goal` 命令没能登记到斜杠命令注册表上，例如名称已被占用。
    CommandRegistration,
    /// 目标的 HTTP 路由没能登记到 HTTP 服务上。
    RouteRegistration,
}

impl std::fmt::Display for ExecutionPlansPluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dependency(_) => f.write_str("execution_plans dependency unavailable"),
            Self::Resource(_) => f.write_str("execution_plans resource registration failed"),
            Self::CommandRegistration => f.write_str("the /goal command could not be registered"),
            Self::RouteRegistration => f.write_str("the goal HTTP route could not be registered"),
        }
    }
}

impl std::error::Error for ExecutionPlansPluginError {}

impl From<ServiceLookupError> for ExecutionPlansPluginError {
    fn from(error: ServiceLookupError) -> Self {
        Self::Dependency(error)
    }
}

impl From<ResourceError> for ExecutionPlansPluginError {
    fn from(error: ResourceError) -> Self {
        Self::Resource(error)
    }
}

/// 执行计划与目标闭环插件本体。
pub struct ExecutionPlansPlugin;

impl Plugin for ExecutionPlansPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ExecutionPlansPluginError;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }

    /// 上游依赖声明。
    ///
    /// 目标保存在会话元数据里，所以会话元数据服务是必需的依赖：它还没有发布时插件停在等待
    /// 依赖上，不激活。其余三个是可选的，各自只影响一个入口，见模块说明。
    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
            .require::<SessionMetaService>()
            .optional::<AgentRuntimeService>()
            .optional::<SlashCommandRegistryService>()
            .optional::<core_runtime_services::http_server::HttpServerService>()
    }

    /// 装配：构造业务接口，登记三个监听器，发布业务接口，然后登记两个对外入口。
    ///
    /// 三个监听器依次是 Turn 用量核算、续推询问和工具可见性。任何一步失败都返回错误，插件不会以不
    /// 完整的状态激活。
    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &(),
    ) -> Result<(), ExecutionPlansPluginError> {
        let meta = context.service_snapshot::<SessionMetaService>()?;
        // 运行时是可选的：在位时业务接口才能提交目标的第一条输入。
        let mut service = GoalService::new(meta);
        if let Ok(runtime) = context.service_snapshot::<AgentRuntimeService>() {
            service = service.with_runtime(runtime);
        }
        service.set_notifier(goal_update_notifier(&context));
        let service = Arc::new(service);
        mount_turn_accounting(
            &context,
            Arc::new(GoalTurnAccounting::new(Arc::clone(&service))),
        )?;
        mount_continuation(
            &context,
            Arc::new(GoalContinuationListener::new(Arc::clone(&service))),
        )?;
        // 与另外两个监听器一样：登记由插件代次持有，代次退出时自动撤销，装配不保留登记句柄。
        mount_visibility(&context)?;
        context.provide(Arc::new(GoalServiceHandle(Arc::clone(&service))))?;
        register_command(&context, Arc::clone(&service))?;
        register_route(&context, service)?;
        Ok(())
    }
}

/// 在斜杠命令注册表上登记 `/goal`。
///
/// 注册表不在位时不登记，其余功能照常工作。注册句柄交给一个与插件代次同寿命的任务：代次退出时
/// 任务被取消，句柄随之丢弃，命令自动注销。
///
/// 名称已被别的注册占用时插件装配失败：那说明同一个命令被登记了两次，用户输入 `/goal` 时会执行
/// 另一份实现。
fn register_command(
    context: &PluginRunContext,
    service: Arc<GoalService>,
) -> Result<(), ExecutionPlansPluginError> {
    let Ok(registry) = context.service_snapshot::<SlashCommandRegistryService>() else {
        return Ok(());
    };
    let registration = registry
        .register(
            COMMAND_NAME,
            COMMAND_DESCRIPTION,
            &[],
            Arc::new(GoalCommand::new(service)),
        )
        .map_err(|_| ExecutionPlansPluginError::CommandRegistration)?;
    let cancellation = context.cancellation();
    context
        .spawn_task(async move {
            cancellation.cancelled().await;
            drop(registration);
        })
        .map_err(ResourceError::from)?;
    Ok(())
}

/// 在 HTTP 服务上登记目标接口。
///
/// HTTP 服务不在位时不登记，其余功能照常工作。
fn register_route(
    context: &PluginRunContext,
    service: Arc<GoalService>,
) -> Result<(), ExecutionPlansPluginError> {
    let Ok(http_server) =
        context.service_snapshot::<core_runtime_services::http_server::HttpServerService>()
    else {
        return Ok(());
    };
    let registrar = http_server
        .registrar_for(context)
        .map_err(|_| ExecutionPlansPluginError::RouteRegistration)?;
    http::register(context, &registrar, service)
        .map_err(|_| ExecutionPlansPluginError::RouteRegistration)
}

mod factory;
pub use factory::{Activation, Factory};
