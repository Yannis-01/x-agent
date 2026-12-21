use environment_management_contracts::Field;

const REQUEST_LOG: &str = "CODEAGENT3_LLM_REQUEST_LOG";
const DISABLE_EMPTY_RETRY: &str = "CODEAGENT3_DISABLE_STREAM_API_AUTO_RETRY";
environment_management_contracts::declare!(
    "cac_llm",
    Field::new(REQUEST_LOG),
    Field::new(DISABLE_EMPTY_RETRY),
);

pub(crate) fn empty_retry_disabled() -> bool {
    ENVIRONMENT
        .var_os(DISABLE_EMPTY_RETRY)
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on" | "yes"
            )
        })
}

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
