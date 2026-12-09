//! 建议生成的两层开关之第二层：配置服务里的 `promptSuggestionEnabled`（AR-PSG-04）。
//!
//! 第一层是进程环境变量（[`super::config`]）；本模块读的是配置服务按工作区聚合的字段，
//! 两层取与：任一层关闭都按 `disabled` 抑制。设计稿把这一层放在 appState（`SessionContext`
//! 第 5 层，默认 `false`），Rust 侧对应的可用入口是 `configuration-and-feature-flags` 插件
//! 发布的 `SettingsProvider`：字段 `promptSuggestionEnabled` 已在 `core_wire` 的 ConfigPatch
//! 里声明，本插件是它的拥有者。
//!
//! 读取口径（与 `hook-management` 的配置读取一致）：
//!
//! 1. 按会话 cwd 绑定工作区：`WorkspaceBinding { root: cwd, directory: cwd, enabled_sources:
//!    None, flag_document: None }`；绑定只在本次读取期间存活，读完随 `BoundWorkspace` 释放；
//! 2. `read_config(&workspace, None)` 必须是 `ConfigRead::Workspace`，再按
//!    User → Additional → Project → Local → Flag 的顺序逐层取值，后者覆盖前者；
//! 3. 层状态 `Missing` / `Disabled` 跳过，`values` 里没有该键跳过，`null` 视为未设置；
//! 4. 出现非布尔的取值按「类型不符」处理，整体退回默认值（启用）；
//! 5. 任何一步读不出来都返回 `None`，由调用方回退默认（启用）并记 debug——配置读不出来
//!    不能变成静默禁用功能。
//!
//! 为了让单测不依赖真实配置插件，读取入口是 [`PromptSuggestionSettingsSource`] 端口；
//! 生产实现 [`WorkspaceSettings`] 只是 `SettingsProvider` 的一层薄包装。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, FieldSpec, LayerStatus, Registration, SettingsValue,
    WorkspaceBinding,
};
use context_management_contracts::BoxFuture;

/// 本插件拥有的配置字段：下一步建议开关。
pub const PROMPT_SUGGESTION_ENABLED_FIELD: &str = "promptSuggestionEnabled";

/// 字段默认值：启用（AR-PSG-04 的 env 层默认 `true`，配置层承接同一默认）。
pub const PROMPT_SUGGESTION_ENABLED_DEFAULT: bool = true;

/// 配置字段的拥有者标识：注册 `FieldSpec` 时使用（插件标识，不带 `codeagent.` 前缀）。
pub const SETTINGS_OWNER: &str = "context-prompt-suggestion";

/// 读取顺序：后者覆盖前者。
const LAYER_ORDER: [ConfigSource; 5] = [
    ConfigSource::User,
    ConfigSource::Additional,
    ConfigSource::Project,
    ConfigSource::Local,
    ConfigSource::Flag,
];

/// 本插件要注册的配置声明。
pub fn registration() -> Registration {
    Registration::new(
        SETTINGS_OWNER,
        [FieldSpec::boolean(PROMPT_SUGGESTION_ENABLED_FIELD)
            .default_value(PROMPT_SUGGESTION_ENABLED_DEFAULT)],
    )
}

/// 读取 `promptSuggestionEnabled` 的可注入端口。
///
/// 返回 `None` 表示「读不出来」（配置服务缺席、绑定失败、层里没有该键、类型不符），调用方
/// 按 [`PROMPT_SUGGESTION_ENABLED_DEFAULT`] 回退；返回 `Some(false)` 才是明确的关闭。
pub trait PromptSuggestionSettingsSource: Send + Sync {
    /// 按会话工作目录读取开关。
    fn prompt_suggestion_enabled<'a>(&'a self, cwd: &'a Path) -> BoxFuture<'a, Option<bool>>;
}

/// 生产实现：经配置服务的 `SettingsProvider` 绑定工作区并读一次快照。
pub struct WorkspaceSettings {
    provider: Arc<SettingsProvider>,
}

impl WorkspaceSettings {
    /// 用配置服务提供者构造读取器。
    pub fn new(provider: Arc<SettingsProvider>) -> Self {
        Self { provider }
    }

    /// 工作区绑定：根与工作目录取同一个会话 cwd，源与 Flag 文档都用配置服务的默认解析。
    fn binding(cwd: &Path) -> WorkspaceBinding {
        WorkspaceBinding {
            root: PathBuf::from(cwd),
            directory: PathBuf::from(cwd),
            enabled_sources: None,
            flag_document: None,
        }
    }
}

impl PromptSuggestionSettingsSource for WorkspaceSettings {
    fn prompt_suggestion_enabled<'a>(&'a self, cwd: &'a Path) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async move {
            let workspace = self
                .provider
                .bind_workspace(Self::binding(cwd))
                .await
                .ok()?;
            let read = self.provider.read_config(&workspace, None).await.ok()?;
            let ConfigRead::Workspace(view) = read else {
                return None;
            };
            enabled_from_layers(&view.layers)
        })
    }
}

/// 按层顺序取最后一个有效布尔值；类型不符一律返回 `None`（回退默认）。
///
/// 抽成纯函数是为了在没有配置插件的情况下也能单测层合并语义。
pub fn enabled_from_layers(layers: &[ConfigLayer]) -> Option<bool> {
    let mut enabled = None;
    for source in LAYER_ORDER {
        let Some(layer) = layers.iter().find(|layer| layer.source == source) else {
            continue;
        };
        if !matches!(layer.status, LayerStatus::Included) {
            continue;
        }
        let Some(values) = layer.values.as_ref() else {
            continue;
        };
        match values.get(PROMPT_SUGGESTION_ENABLED_FIELD) {
            // 键缺失与显式 null 都表示这一层没有设置。
            None | Some(SettingsValue::Null) => {}
            Some(SettingsValue::Bool(value)) => enabled = Some(*value),
            Some(_) => return None,
        }
    }
    enabled
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_prompt_suggestion/settings_tests.rs"]
mod settings_tests;
