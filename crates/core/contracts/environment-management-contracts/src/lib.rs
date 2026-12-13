//! 环境变量服务契约。调用方传入自己的 Cordis 运行上下文，由宿主确定访问身份。
mod declaration;
pub mod native;
use cordis_plugin_sdk::{PluginRunContext, Service};
#[doc(hidden)]
pub use linkme;
use std::{
    ffi::{OsStr, OsString},
    io,
    sync::Arc,
};

pub use declaration::{Declaration, Field, IntegerRule, Scope};

/// 同一代次的三个服务共享后端，避免凭据值出现在注册目录中。
pub trait EnvironmentBackend: Send + Sync + 'static {
    #[track_caller]
    fn register_fields(&self, caller: &PluginRunContext, fields: &[Field]) -> io::Result<()>;
    fn catalog(&self) -> io::Result<Vec<Declaration>>;
    fn integer(&self, caller: &PluginRunContext, name: &str) -> io::Result<Option<u64>>;
    #[track_caller]
    fn read_credential(
        &self,
        caller: &PluginRunContext,
        name: &str,
    ) -> io::Result<Option<OsString>>;
    fn read(
        &self,
        caller: &PluginRunContext,
        scope: Scope,
        name: &str,
    ) -> io::Result<Option<OsString>>;
    fn write(
        &self,
        caller: &PluginRunContext,
        scope: Scope,
        name: &str,
        value: Option<&OsStr>,
    ) -> io::Result<()>;
}

/// 运行时声明及不含变量值的目录。
#[derive(Clone)]
pub struct EnvironmentRegistry(Arc<dyn EnvironmentBackend>);

impl Service for EnvironmentRegistry {
    const NAME: &'static str = "codeagent.environment.registry";
}

impl EnvironmentRegistry {
    pub fn new(backend: Arc<dyn EnvironmentBackend>) -> Self {
        Self(backend)
    }

    /// 注册归属于调用插件代次，插件停用时自动撤销。相同声明可重复提交，冲突时整批失败。
    #[track_caller]
    pub fn register_fields(&self, caller: &PluginRunContext, fields: &[Field]) -> io::Result<()> {
        self.0.register_fields(caller, fields)
    }

    pub fn catalog(&self) -> io::Result<Vec<Declaration>> {
        self.0.catalog()
    }
}

/// 仅返回调用插件已注册的变量。空值和未设置的变量分别返回 Some("") 和 None。
#[derive(Clone)]
pub struct EnvironmentProvider(Arc<dyn EnvironmentBackend>);

impl Service for EnvironmentProvider {
    const NAME: &'static str = "codeagent.environment.provider";
}

impl EnvironmentProvider {
    pub fn new(backend: Arc<dyn EnvironmentBackend>) -> Self {
        Self(backend)
    }

    /// 仅 model_custom 可读取经用户配置策略接受的 apiKeyEnv。按此次调用注册精确名称，返回前撤销。
    /// 调用方仍负责拒绝项目级配置中的凭据引用。
    #[track_caller]
    pub fn read_credential(
        &self,
        caller: &PluginRunContext,
        name: &str,
    ) -> io::Result<Option<OsString>> {
        self.0.read_credential(caller, name)
    }

    pub fn integer(&self, caller: &PluginRunContext, name: &str) -> io::Result<Option<u64>> {
        self.0.integer(caller, name)
    }

    pub fn read(
        &self,
        caller: &PluginRunContext,
        scope: Scope,
        name: &str,
    ) -> io::Result<Option<OsString>> {
        self.0.read(caller, scope, name)
    }
}

/// 仅允许调用插件修改注册时指定的作用域。
#[derive(Clone)]
pub struct EnvironmentWriter(Arc<dyn EnvironmentBackend>);

impl Service for EnvironmentWriter {
    const NAME: &'static str = "codeagent.environment.writer";
}

impl EnvironmentWriter {
    pub fn new(backend: Arc<dyn EnvironmentBackend>) -> Self {
        Self(backend)
    }

    /// None 删除指定作用域中的变量。
    pub fn write(
        &self,
        caller: &PluginRunContext,
        scope: Scope,
        name: &str,
        value: Option<&OsStr>,
    ) -> io::Result<()> {
        self.0.write(caller, scope, name, value)
    }
}
