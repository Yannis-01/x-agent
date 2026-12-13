//! 沙箱配置：把配置模块读到的内容转换成有类型的值，校验并补上默认值。
//!
//! 这个模块不判断命令是否进沙箱，也不整理规则；它只负责“配置长什么样”。

use std::path::PathBuf;

/// 用户配置的沙箱规则，各层来源已经由配置模块合并。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxSettings {
    /// 是否启用沙箱；用户没有配置时为 true。
    pub enabled: bool,
    /// 沙箱不可用时拒绝执行（true）还是改为不进沙箱（false）。
    pub fail_if_unavailable: bool,
    /// 命中这些命令时不进沙箱。
    pub excluded_commands: Vec<String>,
    /// 额外允许读取的路径。
    pub allow_read: Vec<PathBuf>,
    /// 额外允许写入的路径。
    pub allow_write: Vec<PathBuf>,
    /// 禁止读取的路径，优先于允许读取的路径。
    pub deny_read: Vec<PathBuf>,
    /// 是否允许联网；用户没有配置时为 true。
    pub network_enabled: bool,
    /// 允许联网时只允许访问的域名；为空表示不限制。
    pub allowed_domains: Vec<String>,
    /// 是否在本地生成审计日志文件；默认否。
    pub audit_log: bool,
    /// 审计日志所在的文件夹；`audit_log` 为 true 时必须填写。
    pub audit_log_directory: Option<PathBuf>,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            fail_if_unavailable: false,
            excluded_commands: Vec::new(),
            allow_read: Vec::new(),
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            network_enabled: true,
            allowed_domains: Vec::new(),
            audit_log: false,
            audit_log_directory: None,
        }
    }
}

impl SandboxSettings {
    /// 从配置模块读到的合并结果里取出沙箱配置。无法识别的取值不生效，
    /// 对应的项保持默认值。
    pub fn from_effective(effective: &serde_json::Value) -> Self {
        let Some(sandbox) = effective.get("sandbox") else {
            return Self::default();
        };
        let mut settings = Self::default();
        if let Some(value) = sandbox.get("enabled").and_then(serde_json::Value::as_bool) {
            settings.enabled = value;
        }
        if let Some(value) = sandbox.get("failIfUnavailable").and_then(serde_json::Value::as_bool) {
            settings.fail_if_unavailable = value;
        }
        settings.excluded_commands = strings(sandbox.get("excludedCommands"));
        if let Some(filesystem) = sandbox.get("filesystem") {
            settings.allow_read = paths(filesystem.get("allowRead"));
            settings.allow_write = paths(filesystem.get("allowWrite"));
            settings.deny_read = paths(filesystem.get("denyRead"));
        }
        if let Some(network) = sandbox.get("network") {
            if let Some(value) = network.get("enabled").and_then(serde_json::Value::as_bool) {
                settings.network_enabled = value;
            }
            settings.allowed_domains = strings(network.get("allowedDomains"));
        }
        if let Some(value) = sandbox.get("auditLog").and_then(serde_json::Value::as_bool) {
            settings.audit_log = value;
        }
        settings.audit_log_directory = sandbox
            .get("auditLogDir")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|directory| !directory.is_empty())
            .map(PathBuf::from);
        settings
    }

    /// 配置自相矛盾的地方：打开了审计日志却没有给出文件夹。
    pub fn validate(&self) -> Result<(), SettingsError> {
        if self.audit_log && self.audit_log_directory.is_none() {
            return Err(SettingsError::MissingAuditLogDirectory);
        }
        Ok(())
    }
}

/// 配置无法使用的原因。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("sandbox.auditLogDir is required when sandbox.auditLog is true")]
    MissingAuditLogDirectory,
}

fn strings(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::trim))
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn paths(value: Option<&serde_json::Value>) -> Vec<PathBuf> {
    strings(value).into_iter().map(PathBuf::from).collect()
}

/// 让配置模块认识沙箱模块使用的配置项；没有登记的配置项不会出现在读取结果里。
pub fn field_registration() -> configuration_and_feature_flags_contracts::settings::Registration {
    use configuration_and_feature_flags_contracts::settings::FieldSpec;
    configuration_and_feature_flags_contracts::settings::Registration::new(
        "sandbox",
        [
            FieldSpec::object("sandbox")
                .properties([
                    FieldSpec::boolean("enabled"),
                    FieldSpec::boolean("failIfUnavailable"),
                    FieldSpec::array("excludedCommands"),
                    FieldSpec::object("filesystem").properties([
                        FieldSpec::array("allowRead"),
                        FieldSpec::array("allowWrite"),
                        FieldSpec::array("denyRead"),
                    ]),
                    FieldSpec::object("network").properties([
                        FieldSpec::boolean("enabled"),
                        FieldSpec::array("allowedDomains"),
                    ]),
                    FieldSpec::boolean("auditLog"),
                    FieldSpec::string("auditLogDir"),
                ]),
        ],
    )
}