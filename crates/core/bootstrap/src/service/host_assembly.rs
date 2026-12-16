//! 产品宿主在默认装配计划之外追加插件与配置。

use super::builtin_runtime::BuiltinRuntime;
use super::startup::{FeatureFlagStartup, FeatureFlagStartupFactory};
use codeagent_plugin_configuration_and_feature_flags::StartupSettings;
use codeagent_plugin_extension_management::TrustedKeyRing;
use codeagent_plugin_hook_management::CodeAgentHooksConfig;
use core_assembly::{Batch, PlanEntry};
use core_contracts::PluginId;
use std::{
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
};

/// 自动生成的宿主条目 ID 前缀；序号保证同一 [`HostAssembly`] 内唯一。
const HOST_ENTRY_PREFIX: &str = "bootstrap.host.";

/// 可信宿主提交的装配扩展。
///
/// 宿主条目与启动锚点合并为一份装配计划，按依赖排序后执行。
/// [`Self::with_pre_assembly`] 与 [`Self::with_post_assembly`] 是常用位置的语法糖。
pub struct HostAssembly {
    session_root: Option<PathBuf>,
    settings: StartupSettings,
    flag_settings_path: Option<PathBuf>,
    package_trust: Option<TrustedKeyRing>,
    feature_flags: Option<FeatureFlagStartupFactory>,
    policy_rules: Vec<codeagent_plugin_security_checks::PolicyRule>,
    /// 可信宿主提供的声明式 Hooks 配置。存在时在 Core 启动阶段挂载。
    declarative_hooks: Option<CodeAgentHooksConfig>,
    /// 本次进程的启动方式，在任何业务插件挂载之前发布；只有一次性的 CLI 运行是非交互式。
    launch: core_runtime_services::LaunchMode,
    /// 宿主条目，按注册顺序合并进装配计划。
    mounts: Vec<HostMountEntry>,
    /// 本进程显式选择的 inspector 端口；`None` 表示不启动 inspector。
    inspector_port: Option<u16>,
    /// 下一个自动生成条目 ID 的序号。
    next_auto_id: usize,
}

impl Default for HostAssembly {
    fn default() -> Self {
        Self {
            session_root: None,
            settings: StartupSettings::default(),
            flag_settings_path: None,
            package_trust: None,
            feature_flags: None,
            policy_rules: Vec::new(),
            // 默认生产装配挂载声明式 Hooks：宿主能力由 Core 自己提供，注册项全部来自 settings。
            declarative_hooks: Some(CodeAgentHooksConfig::native(
                Arc::new(super::hook_host::CoreHookHost::new()),
                Vec::new(),
            )),
            launch: core_runtime_services::LaunchMode::Interactive,
            mounts: Vec::new(),
            inspector_port: None,
            next_auto_id: 0,
        }
    }
}

impl HostAssembly {
    pub(crate) fn with_acp_session_root(mut self, root: Option<PathBuf>) -> Self {
        self.session_root = root;
        self
    }

    /// 可信启动器的插件包信任根，生命周期跟随本次 Cordis 挂载。
    pub fn with_package_trust(mut self, trust: TrustedKeyRing) -> Self {
        self.package_trust = Some(trust);
        self
    }

    /// 使用宿主提供的特性开关配置。
    pub fn with_feature_flags(mut self, feature_flags: FeatureFlagStartup) -> Self {
        self.feature_flags = Some(Box::new(move || feature_flags));
        self
    }

    /// 启动配置只在本次装配中生效。子进程只接收配置文件路径。
    pub(crate) fn with_cli_settings(
        mut self,
        settings: StartupSettings,
        flag_settings_path: Option<PathBuf>,
    ) -> Self {
        self.settings = settings;
        self.flag_settings_path = flag_settings_path;
        self
    }

    /// 供 CLI 与既有构造函数注入惰性的特性开关工厂。
    pub(crate) fn with_feature_flag_factory(
        mut self,
        feature_flags: FeatureFlagStartupFactory,
    ) -> Self {
        self.feature_flags = Some(feature_flags);
        self
    }

    /// 为此服务实例显式启用附加能力规则；规则在启动前校验。
    pub fn with_policy_rules(
        mut self,
        rules: Vec<codeagent_plugin_security_checks::PolicyRule>,
    ) -> Self {
        self.policy_rules = rules;
        self
    }

    /// 使用可信宿主提供的能力启动 Core，并在启动装配阶段挂载声明式 Hooks。
    pub fn with_declarative_hooks(mut self, hooks: CodeAgentHooksConfig) -> Self {
        self.declarative_hooks = Some(hooks);
        self
    }

    /// 本次进程的启动方式，在任何业务插件挂载之前发布。
    pub fn with_launch(mut self, launch: core_runtime_services::LaunchMode) -> Self {
        self.launch = launch;
        self
    }

    /// 本进程显式选择的 inspector 端口；`None` 表示不启动 inspector。
    pub fn with_inspector_port(mut self, port: Option<u16>) -> Self {
        self.inspector_port = port;
        self
    }

    /// 追加一个参与统一排序的宿主插件条目。
    ///
    /// `entry` 声明插件 ID、发布的服务与必需依赖；`mount` 在计划排到该条目时执行。
    /// 宿主条目按注册顺序插在默认装配之前，因此仅依赖 `bootstrap.core` 的条目
    /// 排在默认装配之前，依赖 `bootstrap.default` 的条目排在默认装配之后。
    pub fn with_mount(self, entry: PlanEntry, mount: impl HostMount + 'static) -> Self {
        self.push_entry(entry, mount)
    }

    /// 追加一个在默认运行插件之前执行的装配钩子。
    ///
    /// 等价于依赖 `bootstrap.core` 的计划条目。
    pub fn with_pre_assembly(mut self, mount: impl HostMount + 'static) -> Self {
        let entry = PlanEntry::new(self.next_host_entry_id(), Batch::Domain)
            .requires(super::assembly_plan::CORE_SERVICE);
        self.push_entry(entry, mount)
    }

    /// 追加一个在默认运行插件、声明式 Hooks 与设备凭据之后执行的装配钩子。
    ///
    /// 等价于依赖 `bootstrap.default` 的计划条目。
    pub fn with_post_assembly(mut self, mount: impl HostMount + 'static) -> Self {
        let entry = PlanEntry::new(self.next_host_entry_id(), Batch::Orchestration)
            .requires(super::assembly_plan::DEFAULT_SERVICE);
        self.push_entry(entry, mount)
    }

    /// 按插件 ID 替换一个默认实现。
    ///
    /// 特性开关、Skill 工具、任务清单工具、SSE 事件、会话控制器、输入历史和会话 HTTP 装配段在对应默认挂载点选择实现。
    /// 特性开关替代工厂须发布 `FeatureFlagSdk`。
    ///
    /// 其余替换条目在 `bootstrap.default_plugins` 之后执行：组合根先卸载
    /// `default_plugin_id` 对应的默认实现，再运行 `mount` 挂载替代实现。
    /// 替代实现必须发布原插件对外的服务；卸载默认实现后，依赖它的插件由运行内核
    /// 按既有机制重新解析或重启。
    ///
    /// 默认装配分两个阶段：open 阶段末尾先处理当时已挂载的默认插件；服务阶段才挂载
    /// 的默认插件保留到服务阶段全部默认插件挂载完成之后、开始接纳请求之前再处理。
    /// 两趟结束后仍未匹配的 ID 会使启动失败，并在错误中包含该 ID。
    /// 同一默认 ID 只能替换一次，也不能与宿主追加条目的 ID 重复。
    pub fn with_replacement(
        mut self,
        default_plugin_id: impl Into<PluginId>,
        mount: impl HostMount + 'static,
    ) -> Self {
        let entry = PlanEntry::new(self.next_host_entry_id(), Batch::Orchestration)
            .requires(super::assembly_plan::DEFAULT_SERVICE);
        self.mounts.push(HostMountEntry {
            entry,
            mount: Box::new(mount),
            replacement: Some(default_plugin_id.into()),
        });
        self
    }

    fn next_host_entry_id(&mut self) -> PluginId {
        let plugin_id = PluginId::new(format!("{HOST_ENTRY_PREFIX}{}", self.next_auto_id));
        self.next_auto_id += 1;
        plugin_id
    }

    fn push_entry(mut self, entry: PlanEntry, mount: impl HostMount + 'static) -> Self {
        self.mounts.push(HostMountEntry {
            entry,
            mount: Box::new(mount),
            replacement: None,
        });
        self
    }

    pub(super) fn policy_rules(&self) -> &[codeagent_plugin_security_checks::PolicyRule] {
        &self.policy_rules
    }

    pub(super) fn into_parts(self) -> HostAssemblyParts {
        HostAssemblyParts {
            session_root: self.session_root,
            settings: self.settings,
            flag_settings_path: self.flag_settings_path,
            package_trust: self.package_trust,
            feature_flags: self.feature_flags,
            policy_rules: self.policy_rules,
            declarative_hooks: self.declarative_hooks,
            launch: self.launch,
            mounts: self.mounts,
            inspector_port: self.inspector_port,
        }
    }
}

/// 宿主提交的计划条目及其挂载动作。
pub(super) struct HostMountEntry {
    pub(super) entry: PlanEntry,
    pub(super) mount: Box<dyn HostMount>,
    /// 替换条目要卸载的默认插件 ID；追加条目为 `None`。
    pub(super) replacement: Option<PluginId>,
}

/// 尚未匹配到已挂载默认插件的替换声明，留待服务阶段处理。
pub(super) struct PendingReplacement {
    pub(super) default_plugin_id: PluginId,
    pub(super) mount: Box<dyn HostMount>,
}

/// 承载 open 阶段未匹配的替换声明。
///
/// 组合根把它发布为进程级 Cordis 服务，服务阶段经运行时上下文
/// 取回，因此不需要给 `LocalService` 或 `ServerState` 增加字段。
pub(super) struct PendingReplacements {
    entries: Mutex<Vec<PendingReplacement>>,
}

impl PendingReplacements {
    pub(super) fn new(entries: Vec<PendingReplacement>) -> Self {
        Self {
            entries: Mutex::new(entries),
        }
    }

    fn take_slot(&self, slot: &str) -> Option<Box<dyn HostMount>> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let index = entries
            .iter()
            .position(|entry| entry.default_plugin_id.as_str() == slot)?;
        Some(entries.remove(index).mount)
    }

    fn take(&self) -> Vec<PendingReplacement> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
            .collect()
    }
}

impl cordis_rs::Service for PendingReplacements {
    const NAME: &'static str = "bootstrap.pending-replacements";
}

/// 启动流程消费的装配内容；字段只在 bootstrap 内部可见。
pub(super) struct HostAssemblyParts {
    pub(super) session_root: Option<PathBuf>,
    pub(super) settings: StartupSettings,
    pub(super) flag_settings_path: Option<PathBuf>,
    pub(super) package_trust: Option<TrustedKeyRing>,
    pub(super) feature_flags: Option<FeatureFlagStartupFactory>,
    pub(super) policy_rules: Vec<codeagent_plugin_security_checks::PolicyRule>,
    pub(super) declarative_hooks: Option<CodeAgentHooksConfig>,
    pub(super) launch: core_runtime_services::LaunchMode,
    pub(super) mounts: Vec<HostMountEntry>,
    pub(super) inspector_port: Option<u16>,
}

/// 宿主在装配阶段追加插件的钩子。
///
/// `mount` 在 [`AssemblyContext`] 的生命周期内异步执行；返回错误会沿用启动失败路径，
/// 逆序关停已挂载插件并发布 `RuntimeUnavailable`。
pub trait HostMount: Send {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>;
}

/// 宿主装配钩子可见的上下文；不暴露 bootstrap 私有的运行时实现。
pub struct AssemblyContext<'a> {
    runtime: &'a mut BuiltinRuntime,
    data_dir: &'a Path,
}

impl AssemblyContext<'_> {
    /// 挂载一个受信任插件。返回的句柄可用于等待就绪或在装配失败时退役。
    pub async fn mount<P: cordis_rs::Plugin>(
        &mut self,
        id: PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<Arc<cordis_rs::FiberHandle>> {
        self.runtime.mount_handle(id, plugin, config).await
    }

    /// 卸载一个受信任插件；返回 `false` 表示该 ID 当前没有已挂载的插件。
    pub async fn unmount(&mut self, id: &PluginId) -> io::Result<bool> {
        self.runtime.unmount(id).await
    }

    /// 读取已经发布的类型化服务。服务访问遵守 Cordis 的作用域与退役规则。
    pub fn get<S: cordis_rs::Service>(
        &self,
    ) -> Result<cordis_rs::ServiceRef<S>, cordis_rs::ServiceLookupError> {
        self.runtime.context().get::<S>()
    }

    /// 本次启动的数据目录。
    pub fn data_dir(&self) -> &Path {
        self.data_dir
    }
}

pub(super) async fn run_host_mount(
    mount: Box<dyn HostMount>,
    runtime: &mut BuiltinRuntime,
    data_dir: &Path,
) -> io::Result<()> {
    let mut context = AssemblyContext {
        runtime: &mut *runtime,
        data_dir,
    };
    mount.mount(&mut context).await
}

/// A selected factory must settle the declared slot before assembly continues.
pub(super) async fn mount_selected_replacement(
    slot: &str,
    mount: Box<dyn HostMount>,
    runtime: &mut BuiltinRuntime,
    data_dir: &Path,
) -> io::Result<()> {
    run_host_mount(mount, runtime, data_dir).await?;
    let state = runtime.settled_state(&PluginId::from(slot)).await?;
    if state != Some(cordis_rs::FiberState::Active) {
        return Err(io::Error::other(format!(
            "replacement for `{slot}` did not activate the declared slot: {state:?}"
        )));
    }
    Ok(())
}

/// Resolve a replacement before executing a serving-stage default factory.
pub(super) fn take_serving_replacement(
    context: &cordis_rs::Context,
    slot: &str,
) -> io::Result<Option<Box<dyn HostMount>>> {
    match context.get::<PendingReplacements>() {
        Ok(service) => service
            .call(|pending, _| pending.take_slot(slot))
            .map_err(io::Error::other),
        Err(cordis_rs::ServiceLookupError::Missing { .. }) => Ok(None),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// Mount a serving-stage service at its declared slot. The bootstrap consumer
/// receives the selected generation's service, including when a host supplies it.
pub(super) async fn mount_serving_service<P: cordis_rs::Plugin, S: cordis_rs::Service>(
    runtime: &mut BuiltinRuntime,
    data_dir: &Path,
    default: impl FnOnce() -> (P, P::Config),
) -> io::Result<std::sync::Arc<S>> {
    if let Some(mount) = take_serving_replacement(&runtime.context(), S::NAME)? {
        mount_selected_replacement(S::NAME, mount, runtime, data_dir).await?;
        return runtime.service::<S>().map_err(io::Error::other);
    }
    let (plugin, config) = default();
    runtime.mount_service::<P, S>(plugin, config).await
}

/// Reject a replacement whose slot was disabled or has no serving factory.
pub(super) fn finish_replacements(runtime: &BuiltinRuntime) -> io::Result<()> {
    let pending = match runtime.context().get::<PendingReplacements>() {
        Ok(service) => service
            .call(|pending, _| pending.take())
            .map_err(io::Error::other)?,
        Err(cordis_rs::ServiceLookupError::Missing { .. }) => return Ok(()),
        Err(error) => return Err(io::Error::other(error)),
    };
    if let Some(entry) = pending.first() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "cannot replace plugin `{}`: no enabled replacement slot in this configuration",
                entry.default_plugin_id
            ),
        ));
    }
    Ok(())
}
