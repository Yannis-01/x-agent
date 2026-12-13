//! 用户配置的 OTLP 导出参数。
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(otlp::ENDPOINT),
    Field::new(otlp::SAMPLE_PERCENT),
    Field::new(otlp::BEARER).sensitive(),
);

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
