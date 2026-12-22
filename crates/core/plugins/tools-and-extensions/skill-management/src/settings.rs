//! 与配置模块的对接：登记技能模块使用的配置项，并读取它们的值。
//!
//! 配置模块只返回登记过的字段，所以读取之前先登记。配置模块是可选依赖：
//! 没有挂载时技能模块按默认值工作，功能不受影响。
//!
//! 对接的配置项：
//!
//! - `skillOverrides`：每个技能的可见性状态，`技能名` 对应 `on`、`name-only`、
//!   `user-only` 或 `off`。它优先于状态文件中保存的状态。
//! - `skills.paths`：额外的技能目录，作用域是扩展配置目录。
//! - `skillSearchEnabled`：是否启用技能搜索。启用后，只有按使用记录评分最高的
//!   30 项（见 `extension-assets` 的 `usage` 模块）注入上下文，其余的由模型通过
//!   `skill_search` 工具查找。关闭后全部注入，总长度超过上限时截断描述。
//!   默认启用。
//! - `alwaysResidentSkills`：始终注入上下文的技能和命令，不参与评分。
//! - `allowInlineShellInSkills`：是否允许执行技能和命令正文里的内联命令，默认
//!   不允许，见 `skill_command_contracts::inline_shell`。
//! - `skillUsage`：每个技能和命令的使用次数和最近使用的时间，见 `usage_store`
//!   模块。它保存在 `~/.cac.json` 里，只认用户级的那一份。
//!
//! TODO(配置模块)：配置按工作目录分层（用户级、项目级、本地级）。这里在
//! 挂载时按进程的工作目录读取一次，配置变化时重新读取；按每个请求的工作
//! 目录分别读取还没有做。

use configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, FieldSpec, Registration, WorkspaceBinding, WritableSource,
};
pub use skill_command_contracts::SkillSettings;
use skill_command_contracts::SkillState;
use std::path::Path;

/// 登记的名称，用于区分不同模块登记的字段；写入 `skillUsage` 时也以它为所有者。
pub(crate) const REGISTRANT: &str = "skill_management";
const COMPATIBILITY_ASSETS_OWNER: &str = "compatibility_assets";

/// 让配置模块认识技能模块使用的配置项；没有登记的配置项不会出现在读取结果里。
pub fn skill_field_registration() -> Registration {
    Registration::new(
        REGISTRANT,
        [
            // 技能名到状态的映射，键不是固定的，所以是开放的对象。
            FieldSpec::object("skillOverrides").open(),
            FieldSpec::object("skills").properties([FieldSpec::array("paths")]),
            FieldSpec::boolean("skillSearchEnabled"),
            FieldSpec::boolean(skill_command_contracts::INLINE_SHELL_SETTING),
            FieldSpec::array("alwaysResidentSkills"),
            // 技能名到使用记录的映射。它保存在全局状态文件 `~/.cac.json` 里，
            // 对所有工作目录都是同一份。
            FieldSpec::object("skillUsage")
                .open()
                .in_cac_json()
                .only_in([WritableSource::User]),
        ],
    )
}

fn compatibility_field_registration() -> Registration {
    Registration::new(
        COMPATIBILITY_ASSETS_OWNER,
        [
            FieldSpec::boolean("opencodeCompat").only_in([WritableSource::User]),
            FieldSpec::boolean("claudeCompat").only_in([WritableSource::User]),
            FieldSpec::boolean("agentsCompat").only_in([WritableSource::User]),
        ],
    )
}

/// 从合并后的配置文档中取出与技能有关的设置。取值不合法的字段按默认值
/// 处理，不影响其他字段。
pub fn settings_from_effective(effective: &serde_json::Value) -> SkillSettings {
    let mut settings = SkillSettings::default();
    if let Some(overrides) = effective
        .get("skillOverrides")
        .and_then(|value| value.as_object())
    {
        settings.overrides = overrides
            .iter()
            .filter_map(|(name, state)| {
                state
                    .as_str()
                    .and_then(SkillState::parse)
                    .map(|state| (name.clone(), state))
            })
            .collect();
    }
    if let Some(paths) = effective
        .get("skills")
        .and_then(|skills| skills.get("paths"))
        .and_then(|paths| paths.as_array())
    {
        settings.skill_paths = paths
            .iter()
            .filter_map(|path| path.as_str())
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(names) = effective
        .get("alwaysResidentSkills")
        .and_then(|value| value.as_array())
    {
        settings.always_resident = names
            .iter()
            .filter_map(|name| name.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
    }
    settings.search_enabled = effective
        .get("skillSearchEnabled")
        .and_then(|value| value.as_bool())
        .unwrap_or(settings.search_enabled);
    settings.inline_shell = effective
        .get(skill_command_contracts::INLINE_SHELL_SETTING)
        .and_then(|value| value.as_bool())
        .unwrap_or(settings.inline_shell);
    settings
}

/// 通过配置模块读取一个工作目录下生效的设置。
pub async fn read_skill_settings(
    provider: &SettingsProvider,
    directory: Option<&Path>,
) -> Result<SkillSettings, String> {
    // 没有给出目录时使用进程的当前工作目录，相当于只读取全局配置。
    let directory = directory
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let workspace = provider
        .bind_workspace(WorkspaceBinding {
            root: directory.clone(),
            directory,
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .map_err(|error| error.to_string())?;
    let read = provider
        .read_config(&workspace, None)
        .await
        .map_err(|error| error.to_string())?;
    let ConfigRead::Workspace(view) = read else {
        return Ok(SkillSettings::default());
    };
    let effective = serde_json::to_value(&view.effective).map_err(|error| error.to_string())?;
    Ok(settings_from_effective(&effective))
}

/// Read the effective document for compatibility feature flags.
pub async fn read_compat_settings(
    provider: &SettingsProvider,
    directory: Option<&Path>,
) -> Result<serde_json::Value, String> {
    let directory = directory
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let workspace = provider
        .bind_workspace(WorkspaceBinding {
            root: directory.clone(),
            directory,
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .map_err(|error| error.to_string())?;
    let read = provider
        .read_config(&workspace, None)
        .await
        .map_err(|error| error.to_string())?;
    let ConfigRead::Workspace(view) = read else {
        return Ok(serde_json::Value::Object(Default::default()));
    };
    serde_json::to_value(&view.effective).map_err(|error| error.to_string())
}

/// 在配置模块中登记字段。登记失败只意味着读不到这些配置项，技能模块按
/// 默认值继续工作。
pub fn register_fields(registry: &ConfigSchemaRegistry) {
    if let Err(error) = registry.register_fields(skill_field_registration()) {
        agent_telemetry::event!(Warn, "skill settings could not be registered");
        tracing::warn!(error = %error, "skill settings could not be registered");
    }
    if registry
        .register_fields(compatibility_field_registration())
        .is_err()
    {
        agent_telemetry::event!(Warn, "compatibility asset settings could not be registered");
        tracing::warn!("compatibility asset settings could not be registered");
    }
}

#[cfg(test)]
#[path = "../tests/unit/settings/tests.rs"]
mod tests;
