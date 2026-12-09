//! `context-recap` 的配置接入：自动离场摘要开关 `autoRecapEnabled`。
//!
//! 开关属于配置域（`configuration-and-feature-flags`）：本组件只**声明**字段、**读取**值，
//! 不拥有配置文件。读取路径与会话挂钩：
//!
//! 1. 用会话 cwd（`SessionService::api.get_cwd`）绑定工作区配置视图
//!    （`SettingsProvider::bind_workspace`）；
//! 2. `read_config` 取工作区视图，按 [`AUTO_RECAP_LAYERS`] 的顺序逐层读 `autoRecapEnabled`，
//!    后面的层覆盖前面的层（User → Additional → Project → Local → Flag）；
//! 3. 键缺席、层不可用、读取失败或类型不符一律回退默认（启用）并记 debug。
//!
//! 门控经 [`AutoRecapGate`] 抽象：业务层只依赖这个端口，单元测试用 [`FixedAutoRecap`] 或自建
//! 实现即可覆盖「false 跳过」与「默认启用」，不必挂真实的配置插件。
//!
//! `TODO(config-language)`：全局 language 在仓内**没有**对应配置键——`core_wire` 的 `ConfigPatch`
//! 只有 `autoRecapEnabled`，`configuration-and-feature-flags-contracts` 的 `settings` 里也没有语言
//! 字段。缺的是「全局语言（zh/en）」这条配置契约本身，因此本组件不臆造键名：语言只能由调用方经
//! `generate_recap` 的 `language_override` 通道给出，缺省中文（见 `PromptLanguage::resolve`）。

use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, FieldSpec, LayerStatus, Registration, SettingsError,
    WorkspaceBinding, WorkspaceConfigView,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::SessionService;
use core_contracts::SessionId;

use super::context_recap::PLUGIN_NAME;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context_recap";

/// 配置键：自动离场摘要开关（与 `core_wire` 的 `ConfigPatch` 同名）。
pub const AUTO_RECAP_ENABLED_KEY: &str = "autoRecapEnabled";

/// 缺省值：启用（设计稿「缺省按启用」）。
pub const DEFAULT_AUTO_RECAP_ENABLED: bool = true;

/// 逐层读取的顺序（后者覆盖前者）。
pub const AUTO_RECAP_LAYERS: [ConfigSource; 5] = [
    ConfigSource::User,
    ConfigSource::Additional,
    ConfigSource::Project,
    ConfigSource::Local,
    ConfigSource::Flag,
];

/// 自动离场摘要开关的读取端口。
///
/// 业务层只用这个端口判断是否生成，不关心开关来自配置服务、固定值还是测试替身；端口是异步的，
/// 因为配置读取要绑定工作区并读层。
pub trait AutoRecapGate: Send + Sync {
    /// 该会话是否允许自动离场摘要。
    fn enabled<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, bool>;
}

/// 固定值的开关：缺省装配、配置服务缺席以及单元测试都用它。
#[derive(Clone, Copy, Debug)]
pub struct FixedAutoRecap {
    enabled: bool,
}

impl FixedAutoRecap {
    /// 用固定值构造开关：`true` 表示启用离场摘要。
    pub const fn new(enabled: bool) -> Self {
        Self { enabled }
    }
}

impl AutoRecapGate for FixedAutoRecap {
    fn enabled<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, bool> {
        let enabled = self.enabled;
        Box::pin(async move { enabled })
    }
}

/// 经配置服务读取 `autoRecapEnabled` 的开关。
///
/// 每次判定都重新绑定并读取：开关允许热更新，绑定本身由配置服务缓存，重复绑定不引入额外文件
/// 监视。
pub struct WorkspaceAutoRecap {
    provider: SettingsProvider,
    session: Arc<SessionService>,
}

impl WorkspaceAutoRecap {
    /// 用配置服务与读取 cwd 的会话服务构造。
    pub fn new(provider: SettingsProvider, session: Arc<SessionService>) -> Self {
        Self { provider, session }
    }

    /// 绑定会话 cwd 对应的工作区；读不到 cwd、绑定失败或返回的不是工作区视图时回退默认。
    async fn workspace(&self, session_id: &SessionId) -> Option<WorkspaceConfigView> {
        let cwd = match self.session.api.get_cwd(session_id) {
            Ok(cwd) => cwd,
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "recap_config_cwd_unavailable"
                );
                return None;
            }
        };
        let binding = WorkspaceBinding {
            root: cwd.clone(),
            directory: cwd,
            enabled_sources: None,
            flag_document: None,
        };
        let workspace = match self.provider.bind_workspace(binding).await {
            Ok(workspace) => workspace,
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "recap_config_workspace_unavailable"
                );
                return None;
            }
        };
        let read = match self.provider.read_config(&workspace, None).await {
            Ok(read) => read,
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "recap_config_unavailable"
                );
                return None;
            }
        };
        match read {
            ConfigRead::Workspace(view) => Some(view),
            ConfigRead::Layer(_) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "recap_config_not_a_workspace_view"
                );
                None
            }
        }
    }
}

impl AutoRecapGate for WorkspaceAutoRecap {
    fn enabled<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match self.workspace(session_id).await {
                Some(view) => auto_recap_enabled(&view),
                None => DEFAULT_AUTO_RECAP_ENABLED,
            }
        })
    }
}

/// 从工作区配置视图解出开关：按 [`AUTO_RECAP_LAYERS`] 逐层覆盖，键缺席取默认，类型不符取默认。
pub fn auto_recap_enabled(view: &WorkspaceConfigView) -> bool {
    let mut enabled = DEFAULT_AUTO_RECAP_ENABLED;
    for source in AUTO_RECAP_LAYERS {
        let Some(layer) = view.layers.iter().find(|layer| layer.source == source) else {
            continue;
        };
        match layer.status {
            // 没有这个层、或该层被禁用：不贡献值，继续看下一层。
            LayerStatus::Missing | LayerStatus::Disabled => continue,
            // 该层文件解析失败：整层作废，本层不贡献值。
            LayerStatus::Invalid => {
                tracing::debug!(target: LOG_TARGET, layer = ?source, "recap_config_layer_invalid");
                continue;
            }
            LayerStatus::Included => {}
        }
        let Some(values) = layer.values.as_ref() else {
            continue;
        };
        let Some(value) = values.get(AUTO_RECAP_ENABLED_KEY) else {
            continue;
        };
        match value.as_bool() {
            Some(flag) => enabled = flag,
            None => {
                tracing::debug!(
                    target: LOG_TARGET,
                    layer = ?source,
                    key = AUTO_RECAP_ENABLED_KEY,
                    "recap_config_type_mismatch"
                );
                enabled = DEFAULT_AUTO_RECAP_ENABLED;
            }
        }
    }
    enabled
}

/// 声明本组件拥有的配置字段：`autoRecapEnabled`，布尔，缺省 `true`。
///
/// owner 用插件标识，与服务的 `NAME` 区分：配置域按 owner 判字段归属，重复注册会冲突。
pub fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
    registry.register_fields(Registration::new(
        PLUGIN_NAME,
        [FieldSpec::boolean(AUTO_RECAP_ENABLED_KEY).default_value(DEFAULT_AUTO_RECAP_ENABLED)],
    ))
}
