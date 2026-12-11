//! `execution_plans` 的 Cordis 适配器。
//!
//! 适配层只声明上游依赖与生命周期；goal 的状态迁移、持久化、用量核算、续推判断都在
//! [`crate::goal`] 里。Service 名不是插件身份：逻辑插件身份见 [`crate::DESCRIPTOR`]。
//!
//! 插件需要会话元数据服务（目标保存在会话元数据里）。挂载时它构造 goal 的业务接口，把 Turn
//! 用量核算、续推询问与工具可见性三个监听器登记到 Runtime 的事件上，并把业务接口发布到服务总线上。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::SessionMetaService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, ServiceLookupError};

use crate::goal::continuation::{
    GoalContinuationListener, GoalTurnAccounting, mount_continuation, mount_turn_accounting,
};
use crate::goal::service::{GoalService, GoalServiceHandle};
use crate::goal::visibility::mount_visibility;

/// `execution_plans` 插件的装配错误。
///
/// 错误信息是固定的两句话，不带上游错误的原文：上游错误可能含本机路径。
#[derive(Debug)]
pub enum ExecutionPlansPluginError {
    /// 声明的上游服务在装配时不可用。
    Dependency(ServiceLookupError),
    /// 登记监听器或发布业务接口失败。
    Resource(ResourceError),
}

impl std::fmt::Display for ExecutionPlansPluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dependency(_) => f.write_str("execution_plans dependency unavailable"),
            Self::Resource(_) => f.write_str("execution_plans resource registration failed"),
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
    /// 依赖上，不激活。
    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none().require::<SessionMetaService>()
    }

    /// 装配：构造业务接口，登记三个监听器，发布业务接口。
    ///
    /// 三个监听器依次是 Turn 用量核算、续推询问和工具可见性。任何一步失败都返回错误，插件不会以不
    /// 完整的状态激活。
    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &(),
    ) -> Result<(), ExecutionPlansPluginError> {
        let meta = context.service_snapshot::<SessionMetaService>()?;
        let service = Arc::new(GoalService::new(meta));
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
        context.provide(Arc::new(GoalServiceHandle(service)))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
