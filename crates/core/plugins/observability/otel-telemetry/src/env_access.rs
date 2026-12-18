use environment_management_contracts::Field;

pub(super) const CONFIG_DIR: &str = "CODEAGENT3_CONFIG_DIR";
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
    Field::new(CONFIG_DIR),
    Field::new(ENABLED),
    Field::new(ENDPOINT),
    Field::new(METRICS),
    Field::new(LOGS),
    Field::new(ALLOW_HTTP),
    Field::new(CA_FILE),
    Field::new(HEADERS).sensitive(),
    Field::new(HEADERS_FILE).sensitive(),
    Field::new("CODEAGENT_OTEL_TOKEN").sensitive(),
    Field::new("CODEAGENT_OTEL_PASSWORD").sensitive(),
    Field::new("CODEAGENT_OTEL_API_KEY").sensitive(),
    Field::new("CODEAGENT_OTEL_TRACES_SECRET").sensitive(),
    Field::new("CODEAGENT_OTEL_METRICS_SECRET").sensitive(),
    Field::new("CODEAGENT_OTEL_LOGS_SECRET").sensitive(),
);

// A user settings reference may only name a declared credential slot. In
// particular, never forward a model key or the legacy JSON headers as a token.
pub(crate) fn credential(name: &str) -> Result<String, crate::ConfigError> {
    if !matches!(
        name,
        "CODEAGENT_OTEL_TOKEN"
            | "CODEAGENT_OTEL_PASSWORD"
            | "CODEAGENT_OTEL_API_KEY"
            | "CODEAGENT_OTEL_TRACES_SECRET"
            | "CODEAGENT_OTEL_METRICS_SECRET"
            | "CODEAGENT_OTEL_LOGS_SECRET"
    ) {
        return Err(crate::ConfigError);
    }
    ENVIRONMENT
        .read(name)
        .ok()
        .flatten()
        .and_then(|s| s.into_string().ok())
        .ok_or(crate::ConfigError)
}
