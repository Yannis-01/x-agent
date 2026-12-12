use super::*;
use serde_json::json;

#[test]
fn returned_tool_must_match_the_configured_operation_and_strict_parameters() {
    let decode = |name, arguments| {
        let call: WireCall = serde_json::from_value(json!({
            "id":"tool-1", "type":"function",
            "function":{"name":name, "arguments":arguments},
        }))
        .unwrap();
        call.decode(&[TextOperation::CountCharacters])
    };
    for (name, args) in [
        ("save_artifact", r#"{"text":"hello"}"#),
        ("count_characters", r#"{"text":"hello","path":"some-file"}"#),
        ("count_characters", r#"{"text":"hello","text":"different"}"#),
    ] {
        assert_eq!(decode(name, args), Err(ErrorCategory::Validation));
    }
    assert_eq!(
        decode("count_characters", r#"{"text":"你好"}"#)
            .unwrap()
            .text,
        "你好"
    );
}
