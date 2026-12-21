use super::*;

fn unit_error(code: i32, message: &str) -> SidecarError {
    let mut error = SidecarError::kind(SidecarErrorKind::Internal);
    error.json_rpc = Some(Box::new(JsonRpcError {
        code,
        message: message.to_owned(),
        data: wire::JsonRpcErrorData {
            code: wire::REASON_PLUGIN_FAILED.to_owned(),
            limit_bytes: None,
            read_bytes: None,
            extra: Default::default(),
        },
    }));
    error
}

#[test]
fn local_timeout_detail_is_not_treated_as_not_loaded() {
    let error = SidecarError::kind(SidecarErrorKind::RequestTimeout)
        .with_detail("plugin not loaded after timeout");
    assert!(!is_not_loaded_error(&error));
}

#[test]
fn unit_not_loaded_reply_is_idempotent() {
    assert!(is_not_loaded_error(&unit_error(
        wire::PLUGIN_FAILED,
        "plugin is not loaded"
    )));
}

#[test]
fn other_error_codes_are_not_idempotent() {
    assert!(!is_not_loaded_error(&unit_error(
        wire::INTERNAL_ERROR,
        "plugin is not loaded"
    )));
}
