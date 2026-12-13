//! 遥测导出和本地诊断的启动参数。
use environment_management_contracts::Field;

const LAUNCHER_PID: &str = "CODEAGENT3_LAUNCHER_PID";
const DEFAULT_DEBUG: &str = "CODEAGENT3_DEFAULT_DEBUG";

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(LAUNCHER_PID),
    Field::new(DEFAULT_DEBUG),
    Field::new(otlp::ENDPOINT),
    Field::new(otlp::SAMPLE_PERCENT),
    Field::new(otlp::BEARER).sensitive(),
);

/// SDK 默认转发宿主的标准错误，未显式请求调试时仅输出警告和错误。
pub fn quiet_sdk_diagnostics() -> bool {
    ENVIRONMENT.var_os(LAUNCHER_PID).is_some() && ENVIRONMENT.var_os(DEFAULT_DEBUG).is_none()
}

/// 仅向宿主的 OTLP 配置解析器提供已声明的导出参数。
pub mod otlp {
    use std::env::VarError;

    pub const ENDPOINT: &str = "CODEAGENT_OTLP_ENDPOINT";
    pub const SAMPLE_PERCENT: &str = "CODEAGENT_OTLP_SAMPLE_PERCENT";
    pub const BEARER: &str = "CODEAGENT_OTLP_BEARER_TOKEN";

    pub fn read(key: &str) -> Result<String, VarError> {
        match key {
            ENDPOINT | SAMPLE_PERCENT | BEARER => super::ENVIRONMENT.var(key),
            _ => Err(VarError::NotPresent),
        }
    }
}
