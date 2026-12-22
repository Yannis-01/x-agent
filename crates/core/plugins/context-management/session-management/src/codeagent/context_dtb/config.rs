//! 动态工具预算配置的加载链。
//!
//! 设计层链（高 → 低优先级，逐字段覆盖）：settings.json → 本地 `~/.cac.json` → 云端
//! `/function/query` → 内置默认值
//! （`function_spec/内核/Core-Context/会话/详细设计-内核-上下文-上下文管理.md` L982）。
//!
//! - settings.json 层由配置服务（`SettingsProvider`）读取生效文档，DQTB 只登记并解析自己的字段；
//! - 本地 `~/.cac.json` 是云端配置的本地缓存，按同一组键读取；
//! - 云端层**未接线**：设计只给了「带 auth/gray headers、5s 超时、内存级缓存」这一句，查询地址
//!   来源、令牌来源、灰度头名称与缓存失效策略均无定义，按 `BLOCKED(design)` 处理（见
//!   [`super`] 模块文档）；
//! - 每层都没有声明的字段保留低优先级层的值。

use std::path::PathBuf;
use std::time::Duration;

use context_management_contracts::context::context_dtb::DynamicTurnConfig;
use serde_json::Value;

/// 云端 `/function/query` 的查询超时（设计稿 5s）。
pub const CLOUD_QUERY_TIMEOUT: Duration = Duration::from_secs(5_u64);

/// 配置对象在 settings.json / `.cac.json` 里的键名（收敛后的唯一键）。
pub const CONFIG_OBJECT_KEY: &str = "dynamicTurnBudget";

/// 兼容键名：历史宿主把同一个对象写在 `dtb` 下。
const CONFIG_OBJECT_ALIAS: &str = "dtb";

/// 本地缓存的配置文件名。
const LOCAL_CACHE_FILE: &str = ".cac.json";

/// 配置层级（高 → 低优先级）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigLayer {
    /// 用户 settings.json（经配置服务读取）。
    Settings,
    /// 本地 `.cac.json`（云端配置的本地缓存）。
    LocalCache,
    /// 云端 `/function/query`（设计有该层，契约要素未定义，见模块文档的 `BLOCKED`）。
    Cloud,
    /// 内置默认值（[`DynamicTurnConfig::default`]）。
    Defaults,
}

impl ConfigLayer {
    /// 按高 → 低优先级排列的层。
    pub const CHAIN: [Self; 4] = [
        Self::Settings,
        Self::LocalCache,
        Self::Cloud,
        Self::Defaults,
    ];

    /// 供日志与单测断言的稳定标识。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::LocalCache => "local_cache",
            Self::Cloud => "cloud",
            Self::Defaults => "defaults",
        }
    }
}

/// 一层配置里声明的字段；未声明的字段保留低优先级层的值。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DynamicTurnConfigPatch {
    /// 该层声明的 `enabled`。
    pub enabled: Option<bool>,
    /// 该层声明的 `initialBudget`。
    pub initial_budget: Option<u32>,
    /// 该层声明的 `additionalBudget`。
    pub additional_budget: Option<u32>,
}

impl DynamicTurnConfigPatch {
    /// 从一层 JSON 值解析补丁。
    ///
    /// 键路径已收敛：DQB 对象位于顶层、[`CONFIG_OBJECT_KEY`]（`dynamicTurnBudget`）或兼容别名
    /// `dtb` 之下；字段键为 `enabled` / `initialBudget` / `additionalBudget`（同时接受下划线写法）。
    /// 类型不符的字段按「该层未声明」处理，不影响其它字段。
    pub fn from_value(value: &Value) -> Self {
        let object = nested_budget_object(value).unwrap_or(value);
        let Some(object) = object.as_object() else {
            return Self::default();
        };
        Self {
            enabled: object.get("enabled").and_then(Value::as_bool),
            initial_budget: read_u32(object, "initialBudget", "initial_budget"),
            additional_budget: read_u32(object, "additionalBudget", "additional_budget"),
        }
    }

    /// 该层是否有任何声明（全 `None` 视为该层缺失）。
    pub fn is_empty(self) -> bool {
        self.enabled.is_none() && self.initial_budget.is_none() && self.additional_budget.is_none()
    }

    /// 逐字段覆盖：本层未声明的字段保留 `config` 的当前值。
    pub fn apply_to(self, config: DynamicTurnConfig) -> DynamicTurnConfig {
        DynamicTurnConfig {
            enabled: self.enabled.unwrap_or(config.enabled),
            initial_budget: self.initial_budget.unwrap_or(config.initial_budget),
            additional_budget: self.additional_budget.unwrap_or(config.additional_budget),
        }
    }
}

/// 多级合并：`layers` 按**高 → 低**优先级排列，逐字段覆盖，最后落到 `defaults`。
///
/// 云端层的失败/缺失按设计稿「用默认值继续」处理：调用方只传成功解析出来的层。
pub fn resolve_config(
    defaults: DynamicTurnConfig,
    layers: &[DynamicTurnConfigPatch],
) -> DynamicTurnConfig {
    let mut config = defaults;
    for patch in layers.iter().rev() {
        config = patch.apply_to(config);
    }
    config
}

/// 从配置服务读到的生效文档里取出 DQB 补丁；没有该对象时返回空补丁。
pub fn settings_patch(effective: &Value) -> DynamicTurnConfigPatch {
    DynamicTurnConfigPatch::from_value(effective)
}

/// 本地缓存文件 `~/.cac.json` 的路径；取不到主目录时为 `None`。
pub fn local_cache_path() -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(key)
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .map(|home| home.join(LOCAL_CACHE_FILE))
}

/// 读取本地缓存里的 DQB 补丁。
///
/// 文件缺失、不可读或不是合法 JSON 都按「该层缺失」处理（返回空补丁），不影响其它层。
pub fn read_local_cache() -> DynamicTurnConfigPatch {
    let Some(path) = local_cache_path() else {
        return DynamicTurnConfigPatch::default();
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return DynamicTurnConfigPatch::default();
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) => DynamicTurnConfigPatch::from_value(&value),
        Err(_) => {
            agent_telemetry::event!(Warn, "dtb_local_cache_unparsable");
            tracing::warn!(
                target: super::LOG_TARGET,
                "dtb_local_cache_unparsable"
            );
            DynamicTurnConfigPatch::default()
        }
    }
}

/// 从 `dynamicTurnBudget` / `dtb` 包装层取预算对象。
fn nested_budget_object(value: &Value) -> Option<&Value> {
    let object = value.as_object()?;
    [CONFIG_OBJECT_KEY, CONFIG_OBJECT_ALIAS]
        .iter()
        .find_map(|key| object.get(*key))
        .filter(|value| value.is_object())
}

/// 读取一个 `u32` 字段，兼容驼峰与下划线两种键名。
fn read_u32(object: &serde_json::Map<String, Value>, camel: &str, snake: &str) -> Option<u32> {
    object
        .get(camel)
        .or_else(|| object.get(snake))
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/config.rs"]
mod tests;
