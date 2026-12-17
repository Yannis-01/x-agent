use environment_management_contracts::Field;

pub(super) const ENABLED: &str = "CODEAGENT_OTEL_ENABLED";
pub(super) const ENDPOINT: &str = "CODEAGENT_OTEL_TRACES_ENDPOINT";
pub(super) const METRICS: &str = "CODEAGENT_OTEL_METRICS_ENDPOINT";
pub(super) const LOGS: &str = "CODEAGENT_OTEL_LOGS_ENDPOINT";
pub(super) const ALLOW_HTTP: &str = "CODEAGENT_OTEL_ALLOW_INSECURE_HTTP";
pub(super) const CA_FILE: &str = "CODEAGENT_OTEL_CA_FILE";
pub(super) const HEADERS: &str = "CODEAGENT_OTEL_HEADERS";
pub(super) const HEADERS_FILE: &str = "CODEAGENT_OTEL_HEADERS_FILE";

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(ENABLED),
    Field::new(ENDPOINT),
    Field::new(METRICS),
    Field::new(LOGS),
    Field::new(ALLOW_HTTP),
    Field::new(CA_FILE),
    Field::new(HEADERS).sensitive(),
    Field::new(HEADERS_FILE).sensitive(),
);
