//! Compact 前消息的可见性：`showPreCompactMessages` 设置（默认 true）与进程级 kill switch。
//!
//! 这个开关只管**展示**：`/session/{id}/message` 取消息列表时，为真按「压缩不执行消息替换」
//! 读回压缩前的全量消息，为假直接用会话的模型视图（压缩后的列表）。模型视图本身——即
//! `get_request_context` 组装上下文拿到的 message view、`get_session_messages` 返回的列表——
//! 永远按压缩后的正常消息列表演算，不受这个设置影响，见 [`super::display`]。
//!
//! 环境变量 `CODEAGENT3_DISABLE_PRECOMPACT_SKIP` 为真值时禁用跳过（kill switch），无论设置
//! 如何都展示压缩前的消息。

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, FieldSpec, Registration, SettingsError, WorkspaceBinding,
};
use std::path::Path;

use crate::codeagent::compact_auto::config::{
    FIELD_AUTO_COMPACT_ENABLED, FIELD_AUTO_COMPACT_THRESHOLD,
};
use crate::codeagent::compact_range::config::FIELD_COMPRESS_RANGE_ENABLED;

/// 设置项：是否展示 compact 前的消息。
pub const FIELD_SHOW_PRE_COMPACT_MESSAGES: &str = "showPreCompactMessages";

/// 进程级环境变量：真值时禁用 preCompact 跳过（kill switch）。
pub const ENV_DISABLE_PRECOMPACT_SKIP: &str = "CODEAGENT3_DISABLE_PRECOMPACT_SKIP";

/// 环境开关真值判定：变量存在且值非空、不等于 `"0"`、不等于 `"false"`。
fn env_flag(name: &str) -> bool {
    crate::env_access::ENVIRONMENT
        .var(name)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

/// 进程级 kill switch 是否生效。
pub fn env_disables_skip() -> bool {
    env_flag(ENV_DISABLE_PRECOMPACT_SKIP)
}

/// 把本逻辑插件（session_management）拥有的设置项登记进配置目录。
///
/// 配置目录按插件 ID 只接受一组字段：同一插件的各个组件（会话、自动压缩）都登记这同一份
/// 完整清单，重复登记同一份是空操作。`showPreCompactMessages` 与 `autoCompactEnabled`
/// 默认为 `true`；未配置 `autoCompactThrd` 时阈值回退到构建期比例。
pub fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
    registry.register_fields(Registration::new(
        crate::PLUGIN_ID,
        [
            FieldSpec::boolean(FIELD_SHOW_PRE_COMPACT_MESSAGES).default_value(true),
            FieldSpec::boolean(FIELD_AUTO_COMPACT_ENABLED).default_value(true),
            FieldSpec::number(FIELD_AUTO_COMPACT_THRESHOLD).range(0.0_f64, 1.0_f64),
            FieldSpec::boolean(FIELD_COMPRESS_RANGE_ENABLED).default_value(false),
        ],
    ))
}

/// 生效值：kill switch 优先；其次是设置里的 `showPreCompactMessages`；读不到时按默认 `true`。
pub async fn show_pre_compact_messages(
    settings: Option<&SettingsProvider>,
    directory: Option<&Path>,
) -> bool {
    if env_disables_skip() {
        return true;
    }
    let (Some(settings), Some(directory)) = (settings, directory) else {
        return true;
    };
    configured(settings, directory).await.unwrap_or(true)
}

/// 读设置里的 `showPreCompactMessages`：工作目录决定合并哪一份项目配置，全局用户配置总是参与。
/// 读不到工作区、不是工作区视图、字段缺失或不是布尔值时返回 `None`，由调用方回退到默认值。
async fn configured(settings: &SettingsProvider, directory: &Path) -> Option<bool> {
    let workspace = settings
        .bind_workspace(WorkspaceBinding {
            root: directory.to_path_buf(),
            directory: directory.to_path_buf(),
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .ok()?;
    let ConfigRead::Workspace(view) = settings.read_config(&workspace, None).await.ok()? else {
        return None;
    };
    let effective = serde_json::to_value(&view.effective).ok()?;
    effective.get(FIELD_SHOW_PRE_COMPACT_MESSAGES)?.as_bool()
}
