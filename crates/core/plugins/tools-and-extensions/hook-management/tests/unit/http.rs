use super::*;
#[test]
fn complete_multiline_and_legacy_final_line_http_decisions_are_preserved() {
    let decision = serde_json::json!({"hookSpecificOutput":{"permissionDecision":"deny"}});
    for body in [
        serde_json::to_string_pretty(&decision).unwrap(),
        format!("legacy preamble\n{}\n", decision),
    ] {
        assert_eq!(response_document(body.as_bytes()).unwrap(), decision);
    }
}
#[test]
fn malformed_or_non_utf8_http_output_is_not_a_decision() {
    for body in [
        b"{\ninvalid\n}".as_slice(),
        b"".as_slice(),
        b"\xff".as_slice(),
    ] {
        assert!(response_document(body).is_err());
    }
}
