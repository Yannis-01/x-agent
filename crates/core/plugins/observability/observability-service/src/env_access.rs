//! 用户配置的 OTLP 导出参数。
use environment_management_contracts::Field;

pub(crate) const ENDPOINT: &str = "CODEAGENT_OTLP_ENDPOINT";
pub(crate) const SAMPLE_PERCENT: &str = "CODEAGENT_OTLP_SAMPLE_PERCENT";
pub(crate) const BEARER: &str = "CODEAGENT_OTLP_BEARER_TOKEN";

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(ENDPOINT),
    Field::new(SAMPLE_PERCENT),
    Field::new(BEARER).sensitive(),
);
