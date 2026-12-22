//! Cordis 装配基座：把契约层替身作为 Cordis 服务挂载，再挂被测插件。
//!
//! 本 crate 的生产代码只经 `cordis-plugin-sdk` 使用 Cordis，因此测试里也只依赖 SDK 导出的
//! `Runtime` / `Context` / `PreparedPlugin`。两个小插件把"宿主已经装好某个服务"这件事表达出来：
//!
//! - [`Provides`]：`context.provide(Arc<S>)`，等价于宿主在装配期发布一个可用服务；
//! - [`ProvidesEmpty`]：`context.provide_optional::<S>(None)`，等价于宿主**预留了槽位但没有值**。
//!   注入声明被满足（框架不会让装配停在等待依赖上），读取时才失败——这正是"必需服务缺席"的
//!   可触发形状：依赖门禁在前一种形状下会让插件停在 `Pending`，`apply` 根本不会运行。
//!
//! 这两个插件只服务测试：它们没有状态、没有代次语义，也不模拟真实 provider 的错误路径。

use std::io;
use std::marker::PhantomData;
use std::sync::Arc;

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};

/// Records what a plugin registered with the permission exempt registry.
#[derive(Clone, Default)]
pub struct RecordingExemptRegistry {
    /// Every registry interaction, in order.
    pub calls: Arc<std::sync::Mutex<Vec<ExemptCall>>>,
}

/// One recorded exempt-registry interaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExemptCall {
    /// A registration with the given source and tool names.
    Register { source: String, tools: Option<Vec<String>> },
    /// An unregistration.
    Unregister,
}

struct ExemptRecorder(RecordingExemptRegistry);

impl permission_contracts::ManagePermissionExemptTools for ExemptRecorder {
    fn register(
        &self,
        source: tool_execution_contracts::ToolSourceId,
        tools: Option<Vec<tool_execution_contracts::ToolName>>,
    ) -> permission_contracts::PermissionExemptRegistration {
        self.0.calls.lock().unwrap().push(ExemptCall::Register {
            source: source.as_str().to_owned(),
            tools: tools.map(|tools| {
                tools
                    .iter()
                    .map(|tool| tool.as_str().to_owned())
                    .collect()
            }),
        });
        permission_contracts::PermissionExemptRegistration::new()
    }
    fn unregister(&self, _registration: &permission_contracts::PermissionExemptRegistration) {
        self.0.calls.lock().unwrap().push(ExemptCall::Unregister);
    }
    fn is_exempt(
        &self,
        _source: &tool_execution_contracts::ToolSourceId,
        _name: &tool_execution_contracts::ToolName,
    ) -> bool {
        false
    }
}

impl RecordingExemptRegistry {
    /// The published service slot wrapping this recorder.
    pub fn service(&self) -> Arc<permission_contracts::PermissionExemptToolsService> {
        Arc::new(permission_contracts::PermissionExemptToolsService::new(Arc::new(
            ExemptRecorder(self.clone()),
        )))
    }

    /// A snapshot of the recorded interactions.
    pub fn recorded(&self) -> Vec<ExemptCall> {
        self.calls.lock().unwrap().clone()
    }
}

/// 发布一个已构造服务的插件。
pub struct Provides<S: Service> {
    /// 要发布的服务实例。
    value: Arc<S>,
}

impl<S: Service> Provides<S> {
    /// 用给定实例构造插件。
    pub fn new(value: Arc<S>) -> Self {
        Self { value }
    }
}

impl<S: Service> Plugin for Provides<S> {
    type Config = ();
    type Input = ();
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    /// 用服务名作为插件名：注册名不是插件身份，这里只影响诊断。
    fn name(&self) -> &str {
        S::NAME
    }

    /// 没有输入需要校验。
    fn prepare(&self, _config: ()) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    /// 测试替身不依赖其他服务。
    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    /// 发布服务；发布失败只可能是槽位已被占用。
    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(self.value.clone())
            .map(|_| ())
            .map_err(|_| io::Error::other("the fake service could not be published"))
    }
}

/// 把服务槽登记为**空**的插件：注入声明被满足，但读取方拿到"未发布"。
pub struct ProvidesEmpty<S: Service>(PhantomData<S>);

impl<S: Service> ProvidesEmpty<S> {
    /// 构造一个只为 `S` 预留空槽位的插件。
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<S: Service> Default for ProvidesEmpty<S> {
    /// 与 [`ProvidesEmpty::new`] 相同。
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Service> Plugin for ProvidesEmpty<S> {
    type Config = ();
    type Input = ();
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    /// 与 [`Provides`] 同一口径：服务名只用于诊断。
    fn name(&self) -> &str {
        S::NAME
    }

    /// 没有输入需要校验。
    fn prepare(&self, _config: ()) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    /// 测试替身不依赖其他服务。
    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    /// 只预留槽位，不发布值。
    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide_optional::<S>(None)
            .map(|_| ())
            .map_err(|_| io::Error::other("the empty fake slot could not be published"))
    }
}
