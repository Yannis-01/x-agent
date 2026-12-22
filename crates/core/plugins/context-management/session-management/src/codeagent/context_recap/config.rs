//! `context-recap` 的配置接入：自动离场摘要开关 `autoRecapEnabled` 与偏好语言 `language`。
//!
//! 两个键都属于配置域（`configuration-and-feature-flags`）：本组件只**声明**字段、**读取**值，
//! 不拥有配置文件；字段由本插件自注册（[`register_fields`]，owner 为插件标识），不依赖配置域
//! 预置键表。两个键在配置总表里各有条目：
//!
//! - `autoRecapEnabled`：`.cac.json` 用户级「界面」组（
//!   `system_spec/内核/基础设施/系统设计-内核-基础设施-配置管理-配置总表.md` L298）；
//! - `language`：settings.json「UI 与展示」组——**偏好语言（影响回复和语音听写，注入 system
//!   prompt 语言段）**（同文件 L169）。它是全局偏好，不是本插件私有键；本插件的会话回顾只是
//!   该偏好的消费者之一（另一个设计内消费者是 system prompt 的语言段，本仓尚未接线，见
//!   `codeagent::context_prompt` 的内置段说明）。
//!
//! 读取路径与会话挂钩：
//!
//! 1. 用会话 cwd（`SessionService::api.get_cwd`）绑定工作区配置视图
//!    （`SettingsProvider::bind_workspace`）；
//! 2. `read_config` 取工作区视图，按 [`AUTO_RECAP_LAYERS`] 的顺序逐层读 `autoRecapEnabled` /
//!    `language`，后面的层覆盖前面的层（User → Additional → Project → Local → Flag）；
//! 3. 键缺席、层不可用、读取失败或类型不符一律回退默认（开关启用、语言未设置）并记 debug。
//!
//! 门控经 [`AutoRecapGate`] / [`GlobalLanguageGate`] 抽象：业务层只依赖这两个端口，单元测试用
//! [`FixedAutoRecap`] / [`FixedGlobalLanguage`] 或自建实现即可覆盖「false 跳过」「默认启用」
//! 「全局 en」「未设置」等分支，不必挂真实的配置插件。
//!
//! 回顾提示词的文案语言按 `PromptLanguage::resolve` 收口：调用方 `language_override` > 全局偏好
//! `language` > 缺省中文（回顾只借用该偏好决定提示词文案，未定义该键的取值域以外语义）；
//! 缺省空串表示用户没有设置偏好。

use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, Document, FieldSpec, LayerStatus, Registration, SettingsError,
    WorkspaceBinding, WorkspaceConfigView,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_recap::Language;
use context_management_contracts::session::service::SessionService;
use core_contracts::SessionId;

use super::context_recap::PLUGIN_NAME;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context_recap";

/// 配置键：自动离场摘要开关（与 `core_wire` 的 `ConfigPatch` 同名）。
pub const AUTO_RECAP_ENABLED_KEY: &str = "autoRecapEnabled";

/// 配置键：偏好语言（全局，空串 = 未设置）。
///
/// 语义以配置总表为准：影响回复与语音听写，并注入 system prompt 语言段（
/// `系统设计-内核-基础设施-配置管理-配置总表.md` L169）。会话回顾只消费其中「回复语言」这一面。
pub const LANGUAGE_KEY: &str = "language";

/// 语言键的缺省值：空串表示用户没有设置偏好语言，回顾提示词回退中文文案。
pub const DEFAULT_LANGUAGE: &str = "";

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

/// 偏好语言（配置总表 `language`）的读取端口。
///
/// 语义与 [`AutoRecapGate`] 一致：按会话 cwd 绑定工作区读配置，读不到就是「未设置」。端口只
/// 回答「用户偏好的语言是什么」，不改变该键在配置总表里的全局含义。
pub trait GlobalLanguageGate: Send + Sync {
    /// 偏好语言配置；`None` 表示未设置（或读不到），由调用方回退缺省中文。
    fn language<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Option<Language>>;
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

/// 固定值的偏好语言：配置服务缺席、缺省装配与单元测试都用它。
#[derive(Clone, Debug)]
pub struct FixedGlobalLanguage {
    language: Option<Language>,
}

impl FixedGlobalLanguage {
    /// 用固定值构造：`None` 表示未设置（解析回退中文）。
    pub const fn new(language: Option<Language>) -> Self {
        Self { language }
    }
}

impl Default for FixedGlobalLanguage {
    fn default() -> Self {
        Self::new(None)
    }
}

impl GlobalLanguageGate for FixedGlobalLanguage {
    fn language<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, Option<Language>> {
        let language = self.language.clone();
        Box::pin(async move { language })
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
}

impl AutoRecapGate for WorkspaceAutoRecap {
    fn enabled<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match workspace_view(&self.provider, &self.session, session_id).await {
                Some(view) => auto_recap_enabled(&view),
                None => DEFAULT_AUTO_RECAP_ENABLED,
            }
        })
    }
}

/// 经配置服务读取全局 `language` 的语言端口。
///
/// 与 [`WorkspaceAutoRecap`] 共用同一套绑定与读取：偏好语言同样是工作区配置里的一项，
/// 因此按会话 cwd 绑定，项目级配置也能生效。
pub struct WorkspaceGlobalLanguage {
    provider: SettingsProvider,
    session: Arc<SessionService>,
}

impl WorkspaceGlobalLanguage {
    /// 用配置服务与读取 cwd 的会话服务构造。
    pub fn new(provider: SettingsProvider, session: Arc<SessionService>) -> Self {
        Self { provider, session }
    }
}

impl GlobalLanguageGate for WorkspaceGlobalLanguage {
    fn language<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Option<Language>> {
        Box::pin(async move {
            let view = workspace_view(&self.provider, &self.session, session_id).await?;
            global_language_from_view(&view)
        })
    }
}

/// 绑定会话 cwd 对应的工作区并读生效视图。
///
/// 读不到 cwd、绑定失败、读取失败或返回的不是工作区视图都返回 `None`，调用方按缺省值处理。
async fn workspace_view(
    provider: &SettingsProvider,
    session: &SessionService,
    session_id: &SessionId,
) -> Option<WorkspaceConfigView> {
    let cwd = match session.api.get_cwd(session_id) {
        Ok(cwd) => cwd,
        Err(_) => {
            agent_telemetry::event!(
                Debug,
                "recap_config_cwd_unavailable",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = "session_cwd",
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
    let workspace = match provider.bind_workspace(binding).await {
        Ok(workspace) => workspace,
        Err(_) => {
            agent_telemetry::event!(
                Debug,
                "recap_config_workspace_unavailable",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = "workspace",
                "recap_config_workspace_unavailable"
            );
            return None;
        }
    };
    let read = match provider.read_config(&workspace, None).await {
        Ok(read) => read,
        Err(_) => {
            agent_telemetry::event!(
                Debug,
                "recap_config_unavailable",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = "settings_read",
                "recap_config_unavailable"
            );
            return None;
        }
    };
    match read {
        ConfigRead::Workspace(view) => Some(view),
        ConfigRead::Layer(_) => {
            agent_telemetry::event!(
                Debug,
                "recap_config_not_a_workspace_view",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "recap_config_not_a_workspace_view"
            );
            None
        }
    }
}

/// 某一层贡献的值：层缺席、被禁用或解析失败时返回 `None`（该层不贡献值）。
fn layer_values(view: &WorkspaceConfigView, source: ConfigSource) -> Option<&Document> {
    let layer = view.layers.iter().find(|layer| layer.source == source)?;
    match layer.status {
        // 没有这个层、或该层被禁用：不贡献值，继续看下一层。
        LayerStatus::Missing | LayerStatus::Disabled => None,
        // 该层文件解析失败：整层作废，本层不贡献值。
        LayerStatus::Invalid => {
            agent_telemetry::event!(Debug, "recap_config_layer_invalid");
            tracing::debug!(target: LOG_TARGET, layer = ?source, "recap_config_layer_invalid");
            None
        }
        LayerStatus::Included => layer.values.as_ref(),
    }
}

/// 从工作区配置视图解出开关：按 [`AUTO_RECAP_LAYERS`] 逐层覆盖，键缺席取默认，类型不符取默认。
pub fn auto_recap_enabled(view: &WorkspaceConfigView) -> bool {
    let mut enabled = DEFAULT_AUTO_RECAP_ENABLED;
    for source in AUTO_RECAP_LAYERS {
        let Some(value) =
            layer_values(view, source).and_then(|vals| vals.get(AUTO_RECAP_ENABLED_KEY))
        else {
            continue;
        };
        match value.as_bool() {
            Some(flag) => enabled = flag,
            None => {
                agent_telemetry::event!(Debug, "recap_config_type_mismatch");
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

/// 从工作区配置视图解出偏好语言：按 [`AUTO_RECAP_LAYERS`] 逐层覆盖，只把非空字符串当配置。
///
/// 空串（含只有空白）按「未设置」处理，不覆盖低优先级层的值；类型不符同样跳过本层并记 debug。
pub fn global_language_from_view(view: &WorkspaceConfigView) -> Option<Language> {
    let mut language = None;
    for source in AUTO_RECAP_LAYERS {
        let Some(value) = layer_values(view, source).and_then(|vals| vals.get(LANGUAGE_KEY)) else {
            continue;
        };
        let Some(raw) = value.as_str() else {
            agent_telemetry::event!(Debug, "recap_config_type_mismatch");
            tracing::debug!(
                target: LOG_TARGET,
                layer = ?source,
                key = LANGUAGE_KEY,
                "recap_config_type_mismatch"
            );
            continue;
        };
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            language = Some(Language(trimmed.to_owned()));
        }
    }
    language
}

/// 声明本组件拥有的配置字段：`autoRecapEnabled`（布尔，缺省 `true`）与 `language`
/// （字符串，缺省空串 = 未设置）。
///
/// owner 用插件标识，与服务的 `NAME` 区分：配置域按 owner 判字段归属，重复注册会冲突。
pub fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
    registry.register_fields(Registration::new(
        PLUGIN_NAME,
        [
            FieldSpec::boolean(AUTO_RECAP_ENABLED_KEY).default_value(DEFAULT_AUTO_RECAP_ENABLED),
            FieldSpec::string(LANGUAGE_KEY).default_value(DEFAULT_LANGUAGE),
        ],
    ))
}
