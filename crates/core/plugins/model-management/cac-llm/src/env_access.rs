use environment_management_contracts::Field;

const REQUEST_LOG: &str = "CODEAGENT3_LLM_REQUEST_LOG";
const EXTRA_BODY: &str = "CODEAGENT3_EXTRA_BODY";
const EXTRA_METADATA: &str = "CODEAGENT3_EXTRA_METADATA";
const STREAM_IDLE: &str = "CODEAGENT3_STREAM_IDLE_TIMEOUT_MS";
const STREAM_TOTAL: &str = "CODEAGENT3_STREAM_END_TO_END_TIMEOUT_MS";
const API_TIMEOUT: &str = "API_TIMEOUT_MS";

environment_management_contracts::declare!(
    "cac_llm",
    Field::new(REQUEST_LOG),
    Field::new(EXTRA_BODY).sensitive(),
    Field::new(EXTRA_METADATA).sensitive(),
    Field::new(STREAM_IDLE),
    Field::new(STREAM_TOTAL),
    Field::new(API_TIMEOUT),
);

pub(crate) fn extra_body() -> Option<String> {
    ENVIRONMENT.var(EXTRA_BODY).ok()
}

pub(crate) fn extra_metadata() -> Option<String> {
    ENVIRONMENT.var(EXTRA_METADATA).ok()
}

pub(crate) fn timeouts(
    streaming: bool,
) -> (Option<std::time::Duration>, Option<std::time::Duration>) {
    resolve_timeouts(streaming, |key| ENVIRONMENT.var(key).ok())
}

fn resolve_timeouts(
    streaming: bool,
    get: impl Fn(&str) -> Option<String>,
) -> (Option<std::time::Duration>, Option<std::time::Duration>) {
    let read = |key| get(key).as_deref().and_then(milliseconds);
    let api = read(API_TIMEOUT);
    if streaming {
        (read(STREAM_IDLE), read(STREAM_TOTAL).or(api))
    } else {
        (None, api)
    }
}

fn milliseconds(raw: &str) -> Option<std::time::Duration> {
    let value = raw.trim().parse::<std::num::NonZeroU32>().ok()?;
    Some(std::time::Duration::from_millis(value.get().into()))
}

#[cfg(test)]
#[path = "../tests/unit/env_access.rs"]
mod tests;

pub(crate) fn request_log_enabled() -> bool {
    enabled(
        ENVIRONMENT
            .var_os(REQUEST_LOG)
            .as_deref()
            .and_then(|v| v.to_str()),
    )
}

pub(crate) fn enabled(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}
