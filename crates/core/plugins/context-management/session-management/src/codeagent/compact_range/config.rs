//! `compact-range` 的进程级配置：区间压缩开关。
//!
//! `compressRangeEnabled` 默认关闭：关闭时消息 id 标签、系统提示词 guidance 段与
//! `range-compress` 工具都不出现，功能对模型完全不可见。开关在进程启动时读取一次
//! （`CODEAGENT3_COMPRESS_RANGE` 显式开/关，`DISABLE_COMPRESS_RANGE` 作为杀开关优先关闭；
//! 用户设置 `compressRangeEnabled` 只覆盖默认值，不能绕过显式禁用）。

use std::path::Path;

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{ConfigRead, WorkspaceBinding};
use tool_execution_contracts::ScopeKey;

/// 设置项：是否启用区间压缩（缺省关闭）。
pub const FIELD_COMPRESS_RANGE_ENABLED: &str = "compressRangeEnabled";

/// 进程级开关的三种状态：显式禁用、未配置（由用户设置决定）、显式启用。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompactRangeMode {
    /// 显式禁用（杀开关或显式关闭），用户设置不能覆盖。
    Disabled,
    /// 未配置：由用户设置 `compressRangeEnabled` 决定，缺省关闭。
    Default,
    /// 显式启用。
    Enabled,
}

/// 区间压缩配置。
#[derive(Clone, Debug)]
pub struct CompactRangeConfig {
    /// 进程级开关状态。
    pub mode: CompactRangeMode,
    /// 工具运行时根作用域；`None` 表示宿主没有工具运行时。
    pub tool_scope: Option<ScopeKey>,
}

impl Default for CompactRangeConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl CompactRangeConfig {
    /// 从环境服务读取配置：杀开关优先，其次是显式开/关；都未设置时为 [`CompactRangeMode::Default`]。
    pub fn from_env() -> Self {
        let mode = if env_flag("DISABLE_COMPRESS_RANGE") {
            CompactRangeMode::Disabled
        } else {
            match crate::env_access::ENVIRONMENT.var("CODEAGENT3_COMPRESS_RANGE") {
                Ok(value) if !value.is_empty() && value != "0" && value != "false" => {
                    CompactRangeMode::Enabled
                }
                // 显式关闭与未配置不同：前者不能被用户设置打开。
                Ok(_) => CompactRangeMode::Disabled,
                Err(_) => CompactRangeMode::Default,
            }
        };
        Self {
            mode,
            tool_scope: None,
        }
    }

    /// 显式关闭的配置：测试与不需要区间压缩的宿主使用。
    pub fn disabled() -> Self {
        Self {
            mode: CompactRangeMode::Disabled,
            tool_scope: None,
        }
    }

    /// 显式启用的配置。
    pub fn enabled() -> Self {
        Self {
            mode: CompactRangeMode::Enabled,
            tool_scope: None,
        }
    }

    /// 按布尔值构造显式开/关配置，便于测试与装配方复用。
    pub fn explicit(enabled: bool) -> Self {
        if enabled {
            Self::enabled()
        } else {
            Self::disabled()
        }
    }

    /// 设置工具作用域，保持开关不变。
    pub fn with_tool_scope(mut self, tool_scope: Option<ScopeKey>) -> Self {
        self.tool_scope = tool_scope;
        self
    }
}

/// 环境开关：存在且不是空串 / `0` / `false` 时为真。
fn env_flag(name: &str) -> bool {
    crate::env_access::ENVIRONMENT
        .var(name)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

/// 读用户全局配置里的 `compressRangeEnabled`；工作目录决定合并哪一份项目配置。
///
/// 读不到工作区、不是工作区视图、字段缺失或不是布尔值时返回 `None`，由调用方回退到默认关闭。
pub async fn read_enabled_from_settings(
    settings: &SettingsProvider,
    directory: &Path,
) -> Option<bool> {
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
    effective.get(FIELD_COMPRESS_RANGE_ENABLED)?.as_bool()
}
