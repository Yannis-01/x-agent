use super::*;

fn sse(output: Value) -> String {
    format!(
        "event: response.completed\r\ndata: {}\r\n\r\n",
        json!({"type":"response.completed","response":{"status":"completed","output":output}})
    )
}

fn tool_response(name: &str, arguments: &str) -> Value {
    json!([{"type":"function_call","id":"fc_42","call_id":"remote_42","name":name,"arguments":arguments}])
}

#[test]
fn accepts_remote_tool_id_and_returns_it_with_the_feedback() {
    let response = tool_response("read", r#"{"path":"notes.txt"}"#);
    let Action::Tool {
        id: Some(id),
        tool: ToolCall::Read { path },
    } = parse_response(sse(response.clone()).as_bytes(), true).unwrap()
    else {
        panic!("expected read");
    };
    let body = request_body(
        &[
            Message::User("check the note".into()),
            Message::Call {
                id: id.clone(),
                tool: ToolCall::Read { path },
            },
            Message::Result {
                id,
                outcome: Ok("TODO".into()),
            },
        ],
        false,
        false,
    );
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["input"][1]["call_id"], "remote_42");
    assert_eq!(body["input"][2]["call_id"], "remote_42");
    assert_eq!(body["input"][2]["type"], "function_call_output");
    assert_eq!(body["tools"].as_array().unwrap().len(), 4);
}

#[test]
fn rejects_disabled_tools_extra_arguments_and_multiple_calls() {
    let edit = tool_response("edit", r#"{"path":"notes.txt","old":"TODO","new":"DONE"}"#);
    assert!(parse_response(sse(edit.clone()).as_bytes(), false).is_err());
    assert!(parse_response(sse(edit.clone()).as_bytes(), true).is_ok());
    let mut read = tool_response("read", r#"{"path":"notes.txt","extra":true}"#);
    assert!(parse_response(sse(read.clone()).as_bytes(), true).is_err());
    let calls = read.as_array_mut().unwrap();
    calls.push(calls[0].clone());
    assert!(parse_response(sse(read.clone()).as_bytes(), true).is_err());
}

#[test]
fn accepts_text_final_but_not_truncated_or_refused_output() {
    let response = sse(
        json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done"}]}]),
    );
    assert!(
        matches!(parse_response(response.as_bytes(), true), Ok(Action::Final(text)) if text == "Done")
    );
    assert!(parse_response(response.trim_end().as_bytes(), true).is_err());
    let refused = sse(
        json!([{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"no"}]}]),
    );
    assert!(parse_response(refused.as_bytes(), true).is_err());
    assert!(parse_response(b"data: {\"type\":\"response.incomplete\"}\n\n", true).is_err());
}
#[test]
fn http_error_reports_only_safe_correlation_metadata() {
    let endpoint = ENDPOINT.parse().unwrap();
    let mut headers = http::HeaderMap::new();
    headers.insert("x-request-id", http::HeaderValue::from_static("req-123"));
    let status = http::StatusCode::INTERNAL_SERVER_ERROR;
    let error = http_error(&endpoint, status, &headers).to_string();
    assert!(error.contains(MODEL) && error.contains(ENDPOINT));
    assert!(error.contains("HTTP 500") && error.contains("req-123"));
    headers.insert(
        "x-request-id",
        http::HeaderValue::from_static("unsafe value"),
    );
    assert!(
        !http_error(&endpoint, status, &headers)
            .to_string()
            .contains("request ID")
    );
}

#[test]
fn accepts_no_arg_tools_only_with_empty_objects() {
    for name in ["list_tree", "system_time"] {
        let response = sse(tool_response(name, "{}"));
        let Ok(Action::Tool { tool, .. }) = parse_response(response.as_bytes(), false) else {
            panic!("expected tool call");
        };
        assert_eq!(wire_tool(&tool), (name, json!({})));
        let response = sse(tool_response(name, r#"{"extra":true}"#));
        assert!(parse_response(response.as_bytes(), false).is_err());
    }
}

#[test]
fn bash_is_demo_only_and_rejects_shell_syntax() {
    let allowed = sse(tool_response("bash", r#"{"command":"ls"}"#));
    assert!(matches!(
        parse_response(allowed.as_bytes(), true),
        Ok(Action::Tool {
            tool: ToolCall::Bash { .. },
            ..
        })
    ));
    assert!(parse_response(allowed.as_bytes(), false).is_err());
    let rejected = sse(tool_response("bash", r#"{"command":"ls; pwd"}"#));
    assert!(parse_response(rejected.as_bytes(), true).is_err());
}

#[test]
fn streams_more_than_old_limit_and_stops_at_completed() {
    let mut decoder = ResponsesStream::default();
    let update = format!(
        "data: {}\r\n\r\n",
        json!({"type":"response.output_text.delta","delta":"x".repeat(4096)})
    );
    for _ in 0..70 {
        assert!(decoder.push(update.as_bytes(), false).unwrap().is_none());
    }
    assert!(decoder.received > 256 * 1024);
    let terminal = sse(
        json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done"}]}]),
    );
    let (first, last) = terminal.as_bytes().split_at(terminal.len() - 1);
    assert!(decoder.push(first, false).unwrap().is_none());
    let mut tail = last.to_vec();
    tail.extend_from_slice(b"data: ignored after completion\n\n");
    assert!(
        matches!(decoder.push(&tail, false).unwrap(), Some(Action::Final(text)) if text == "Done")
    );
}

#[test]
fn distinguishes_event_limit_stream_limit_and_incomplete_stream() {
    let mut decoder = ResponsesStream::default();
    assert!(
        decoder
            .push(&vec![b'x'; MAX_EVENT + 1], false)
            .err()
            .unwrap()
            .to_string()
            .contains("event exceeded")
    );
    let mut decoder = ResponsesStream::default();
    for _ in 0..(MAX_STREAM / MAX_EVENT) {
        let mut heartbeat = vec![b'x'; MAX_EVENT];
        heartbeat[0] = b':';
        heartbeat[MAX_EVENT - 2..].copy_from_slice(b"\n\n");
        assert!(decoder.push(&heartbeat, false).unwrap().is_none());
    }
    assert!(
        decoder
            .unfinished()
            .to_string()
            .contains("ended without response.completed")
    );
    assert!(
        decoder
            .push(b"\n", false)
            .err()
            .unwrap()
            .to_string()
            .contains("stream exceeded")
    );
}

#[test]
fn host_bash_requires_opt_in_and_parses_argv() {
    let wire = sse(tool_response(
        "bash",
        r#"{"command":"printf","args":["%s","a; b"]}"#,
    ));
    assert!(parse_response(wire.as_bytes(), true).is_err());
    let mut decoder = ResponsesStream {
        host_bash: true,
        ..Default::default()
    };
    let Some(Action::Tool { tool, .. }) = decoder.push(wire.as_bytes(), true).unwrap() else {
        panic!("expected tool");
    };
    assert_eq!(
        wire_tool(&tool),
        ("bash", json!({"command":"printf","args":["%s","a; b"]}))
    );
}
