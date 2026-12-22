//! context-prompt-optimize 的配置读取与默认值。
//!
//! 设计稿的配置键是 `settings.promptOptimizer`（`enabled` / `timeoutMs` / `maxOutputChars`），
//! 本组件经配置服务下发：`ConfigSchemaRegistry` 注册字段（[`register_fields`]），
//! `SettingsProvider` 读取工作区视图（[`WorkspaceSettings`]）。
//!
//! 读取口径：
//! - 层顺序照 hook-management：`User → Additional → Project → Local → Flag`，**后者覆盖前者**；
//!   `Plugin` / `UserLocal` 两层不参与（本组件不发布插件级默认值，也不区分用户本地层）。
//! - 整键缺失、单字段缺失、类型不符、读取失败**一律回退默认值**，绝不阻断优化；每次回退记一条
//!   debug 日志，只记键名与原因，不记配置值。
//! - `enabled` **只读取、从不检查其值**（AR-PO-06：开关当前不生效，见 #3247-3248 的死代码处置
//!   决策）；读到的值只作为 `prompt_optimize_started` 的属性输出，供后续接线观察。
//!
//! 单测通过 [`OptimizeSettings`] 注入假实现，不依赖真实配置插件（见
//! `tests/unit/codeagent/context_prompt_optimize/tests.rs`）。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use configuration_and_feature_flags_contracts::BoundWorkspace;
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, FieldSpec, LayerStatus, Registration, SettingsError,
    WorkspaceBinding, WorkspaceConfigView,
};
use context_management_contracts::BoxFuture;

use super::LOG_TARGET;

/// 本插件在配置服务里的 owner 标识（与 [`super::PLUGIN_NAME`] 同一标识）。
pub const SETTINGS_OWNER: &str = "context-prompt-optimize";

/// 设计稿的配置键：`settings.promptOptimizer`。
pub const SETTINGS_KEY: &str = "promptOptimizer";

/// `timeoutMs` 的默认值：单次小模型调用的时限。
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000_u64;

/// `maxOutputChars` 的默认值：最终结果的字符上限。
pub const DEFAULT_MAX_OUTPUT_CHARS: usize = 3_000_usize;

/// 参与读取的配置层，从低到高：后面的层覆盖前面的层（与 hook-management 的层序一致）。
const LAYERS: [ConfigSource; 5] = [
    ConfigSource::User,
    ConfigSource::Additional,
    ConfigSource::Project,
    ConfigSource::Local,
    ConfigSource::Flag,
];

/// 提示词优化配置（`settings.promptOptimizer`）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptOptimizerConfig {
    /// `promptOptimizer.enabled`：只读取、不检查其值（AR-PO-06：开关当前不生效）。
    pub enabled: bool,
    /// `promptOptimizer.timeoutMs`：单次小模型调用的时限。
    pub timeout_ms: u64,
    /// `promptOptimizer.maxOutputChars`：最终结果（含斜杠前缀与拼回的引用）的字符上限。
    pub max_output_chars: usize,
}

impl Default for PromptOptimizerConfig {
    /// 设计稿默认对象 `{timeoutMs:30000, maxOutputChars:3000, telemetryEnabled:true}`；
    /// `telemetryEnabled` 属于遥测开关，本组件按 AR-PO-07 无条件记结构化事件，不建字段。
    fn default() -> Self {
        Self {
            enabled: true,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_output_chars: DEFAULT_MAX_OUTPUT_CHARS,
        }
    }
}

impl PromptOptimizerConfig {
    /// 从 `settings.promptOptimizer` 形状的 JSON 对象读取；字段缺失或类型不符都回退默认值。
    ///
    /// 这是不经配置服务的取值口径（单测与调用方直接给 JSON 时使用）；生产路径经
    /// [`config_from_view`] 按层合并后再走同一个解码函数。
    pub fn from_settings(settings: Option<&serde_json::Value>) -> Self {
        let mut config = Self::default();
        if let Some(serde_json::Value::Object(object)) = settings {
            apply_object(&mut config, object);
        }
        config
    }

    /// 单次模型调用的时限。
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }
}

/// 向配置服务注册本插件拥有的字段：`promptOptimizer.{enabled,timeoutMs,maxOutputChars}`。
///
/// 同一 owner 重复注册由配置服务按错误返回（例如字段已被别的 owner 占用），调用方降级为 warn
/// 并继续提供服务，不影响优化功能。
pub fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
    registry.register_fields(Registration::new(
        SETTINGS_OWNER,
        [FieldSpec::object(SETTINGS_KEY).properties([
            FieldSpec::boolean("enabled").default_value(true),
            FieldSpec::integer("timeoutMs").default_value(DEFAULT_TIMEOUT_MS),
            FieldSpec::integer("maxOutputChars").default_value(DEFAULT_MAX_OUTPUT_CHARS),
        ])],
    ))
}

/// 从工作区配置视图读取 `promptOptimizer`：按 `LAYERS` 的低→高顺序合并各层对象，再解码。
///
/// 合并只覆盖出现过的键，因此高层只给一个字段时其余字段仍取低层或默认值；高层给了类型不符的
/// 值时该字段回退默认值（不是回退到更低层），与「类型不符回退默认值」的口径一致。
pub fn config_from_view(view: &WorkspaceConfigView) -> PromptOptimizerConfig {
    let mut merged = serde_json::Map::new();
    let mut found = false;
    for source in LAYERS {
        let Some(layer) = view.layers.iter().find(|layer| layer.source == source) else {
            continue;
        };
        match layer.status {
            // `Missing`/`Disabled`：这一层没有配置，继续看更高层。
            LayerStatus::Missing | LayerStatus::Disabled => continue,
            LayerStatus::Invalid => {
                agent_telemetry::event!(Debug, "prompt_optimize_settings_fallback");
                tracing::debug!(
                    target: LOG_TARGET,
                    layer = ?source,
                    reason = "layer_invalid",
                    "prompt_optimize_settings_fallback"
                );
                continue;
            }
            LayerStatus::Included => (),
        }
        let Some(value) = layer
            .values
            .as_ref()
            .and_then(|values| values.get(SETTINGS_KEY))
        else {
            continue;
        };
        if !value.is_object() {
            agent_telemetry::event!(Debug, "prompt_optimize_settings_fallback");
            tracing::debug!(
                target: LOG_TARGET,
                layer = ?source,
                key = SETTINGS_KEY,
                reason = "not_an_object",
                "prompt_optimize_settings_fallback"
            );
            continue;
        }
        // `SettingsValue` 保留数字的原始写法，转成 JSON 后整数字段的类型判定与手写 JSON 一致。
        let Ok(serde_json::Value::Object(object)) = serde_json::to_value(value) else {
            agent_telemetry::event!(Debug, "prompt_optimize_settings_fallback");
            tracing::debug!(
                target: LOG_TARGET,
                layer = ?source,
                key = SETTINGS_KEY,
                reason = "unrepresentable",
                "prompt_optimize_settings_fallback"
            );
            continue;
        };
        found = true;
        for (key, value) in object {
            merged.insert(key, value);
        }
    }
    if !found {
        agent_telemetry::event!(Debug, "prompt_optimize_settings_fallback");
        tracing::debug!(
            target: LOG_TARGET,
            key = SETTINGS_KEY,
            reason = "missing",
            "prompt_optimize_settings_fallback"
        );
    }
    let mut config = PromptOptimizerConfig::default();
    apply_object(&mut config, &merged);
    config
}

/// 把一层 `promptOptimizer` 对象的已知字段覆盖进配置；类型不符的字段跳过（保持默认值或更低层的值）。
fn apply_object(
    config: &mut PromptOptimizerConfig,
    object: &serde_json::Map<String, serde_json::Value>,
) {
    if let Some(value) = object.get("enabled") {
        match value.as_bool() {
            Some(enabled) => config.enabled = enabled,
            None => fallback_field("enabled"),
        }
    }
    if let Some(value) = object.get("timeoutMs") {
        match value.as_u64() {
            Some(timeout_ms) => config.timeout_ms = timeout_ms,
            None => fallback_field("timeoutMs"),
        }
    }
    if let Some(value) = object.get("maxOutputChars") {
        match value.as_u64().and_then(|value| usize::try_from(value).ok()) {
            Some(max_output_chars) => config.max_output_chars = max_output_chars,
            None => fallback_field("maxOutputChars"),
        }
    }
}

/// 单个字段类型不符时记一条 debug 并保持默认值。
fn fallback_field(field: &'static str) {
    agent_telemetry::event!(Debug, "prompt_optimize_settings_fallback");
    tracing::debug!(
        target: LOG_TARGET,
        field,
        reason = "type_mismatch",
        "prompt_optimize_settings_fallback"
    );
}

/// 配置读取抽象：业务层每次优化按需读取 `settings.promptOptimizer`。
///
/// 抽象让单测注入固定配置或不依赖真实配置插件；实现方负责把读取失败折算成默认值
/// （[`OptimizeSettings::load`] 不返回错误）。
pub trait OptimizeSettings: Send + Sync {
    /// 读取当前生效的配置；任何读取失败都在实现内部折算成默认值，不阻断优化。
    fn load(&self) -> BoxFuture<'_, PromptOptimizerConfig>;
}

/// 经配置服务读取工作区配置的实现：持有一份打开的工作区绑定，随本次运行代次释放。
pub struct WorkspaceSettings {
    /// 配置服务。
    provider: Arc<SettingsProvider>,
    /// 打开的工作区视图；最后一个绑定释放时关闭缓存与文件监听。
    workspace: BoundWorkspace,
}

impl WorkspaceSettings {
    /// 绑定工作区：本组件没有会话可依，调用方以进程当前目录同时作为工作区根与工作目录。
    pub async fn bind(
        provider: Arc<SettingsProvider>,
        directory: PathBuf,
    ) -> Result<Self, SettingsError> {
        let binding = WorkspaceBinding {
            root: directory.clone(),
            directory,
            enabled_sources: None,
            flag_document: None,
        };
        let workspace = provider.bind_workspace(binding).await?;
        Ok(Self {
            provider,
            workspace,
        })
    }
}

impl OptimizeSettings for WorkspaceSettings {
    fn load(&self) -> BoxFuture<'_, PromptOptimizerConfig> {
        Box::pin(async move {
            match self.provider.read_config(&self.workspace, None).await {
                Ok(ConfigRead::Workspace(view)) => config_from_view(&view),
                Ok(ConfigRead::Layer(_)) => {
                    agent_telemetry::event!(Debug, "prompt_optimize_settings_fallback");
                    tracing::debug!(
                        target: LOG_TARGET,
                        reason = "unexpected_layer_view",
                        "prompt_optimize_settings_fallback"
                    );
                    PromptOptimizerConfig::default()
                }
                Err(_) => {
                    // 配置服务不可用不阻断优化：回退默认值，原因只记错误本身（不含路径与配置值）。
                    agent_telemetry::event!(Debug, "prompt_optimize_settings_fallback");
                    tracing::debug!(
                        target: LOG_TARGET,
                        reason = "read_failed",
                        "error.type" = "settings_read",
                        "prompt_optimize_settings_fallback"
                    );
                    PromptOptimizerConfig::default()
                }
            }
        })
    }
}
