use environment_management_contracts::Field;

const REQUEST_LOG: &str = "CODEAGENT3_LLM_REQUEST_LOG";
environment_management_contracts::declare!("cac_llm", Field::new(REQUEST_LOG));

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
