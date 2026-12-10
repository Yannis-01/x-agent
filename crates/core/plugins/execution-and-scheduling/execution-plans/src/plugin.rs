//! `execution_plans` 的 Cordis 适配器。
//!
//! 适配层只声明上游依赖与生命周期；goal 的状态迁移、持久化、续推判断都在 [`crate::goal`] 里。
//! Service 名不是插件身份：逻辑插件身份见 [`crate::DESCRIPTOR`]。
//!
//! 当前这一代不依赖服务，也不发布服务：goal 的装配随各自的模块逐个接入。

use std::convert::Infallible;
use std::io;

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};

/// 执行计划与目标闭环插件本体。
pub struct ExecutionPlansPlugin;

impl Plugin for ExecutionPlansPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }

    /// 上游依赖声明。
    ///
    /// 本代次没有上游服务，因此声明为空；后续接入 goal 的各项能力时在这里逐个声明。
    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
    }

    /// 装配。
    ///
    /// 本代次不发布服务、不注册工具，`apply` 没有要做的事。
    async fn apply(&self, _context: PluginRunContext, _input: &()) -> Result<(), io::Error> {
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
