use super::*;

#[test]
fn conversation_paths_exclude_discovery_and_other_operations() {
    for path in ["/v1/messages", "/api/v1/chat/completions", "/responses/"] {
        assert!(is_conversation(path), "{path}");
    }
    for path in [
        "/models",
        "/v1/messages/count_tokens",
        "/embeddings",
        "/responses/123",
    ] {
        assert!(!is_conversation(path), "{path}");
    }
}

#[test]
fn paired_dumps_only_include_structure_even_for_post_hook_fields() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("debug");
    let time = Local::now();
    let timestamp = time.to_rfc3339_opts(SecondsFormat::Millis, false);
    for (name, deferred) in [("echo", true), ("read", false)] {
        let dump = Dump::new(dir.clone(), time);
        assert!(dump.suffix.starts_with(&timestamp.replace([':', '.'], "-")));
        let tools = [json!({"name": name, "defer_loading": deferred})];
        let body = json!({
            "model": "https://user:secret@example.org", "metadata": {"api_key":"secret"}, "stream": true, "messages": [{"role": "user", "content": "hello"}],
            "tool_choice": {"type": "function", "function": {"name": name}},
            "tools": [{"type":"function","function":{"name":name,"parameters":{}}}]
        });
        dump.write_tools(&tools).unwrap();
        let read = |prefix: &str| -> Value {
            let path = dir.join(format!("{prefix}-{}.json", dump.suffix));
            let raw = fs::read_to_string(path).unwrap();
            assert!(raw.contains("\n  \""));
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(
            read("raw-codeagent"),
            json!({
                "tools_count": 1, "tools": [{"name": name, "defer_loading": deferred}]
            })
        );
        dump.write_request(&serde_json::to_vec(&body).unwrap())
            .unwrap();
        assert_eq!(
            read("request"),
            json!({
                "timestamp":timestamp, "model":"[redacted]", "streaming":true, "tools_count":1,
                "messages_count":1, "tool_choice":{"type":"specified"}, "full_body":null
            })
        );
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
}

#[test]
fn responses_input_is_counted_without_creating_an_empty_manifest() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("debug");
    Dump::new(dir.clone(), Local::now())
        .write_request(br#"{"model":"x","input":[{},{}]}"#)
        .unwrap();
    let mut files = fs::read_dir(dir).unwrap();
    let path = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(value["messages_count"], 2);
    assert_eq!(value["tools_count"], 0);
    assert_eq!(value["streaming"], false);
    assert_eq!(value.get("tool_choice"), Some(&Value::Null));
}

#[test]
fn diagnostic_ids_preserve_model_names_but_reject_secrets_and_locations() {
    for id in [
        "gpt-4.1-mini",
        "org/model",
        "fixture-provider",
        "served-model",
    ] {
        assert_eq!(diagnostic_id(id), id);
    }
    for id in [
        "https://user:pass@host/model?api_key=secret",
        "SK-proj-private",
        "foo.example.org",
        "127.0.0.1",
        "/home/user/file",
        r"C:\users\private",
        &"x".repeat(97),
    ] {
        assert_eq!(diagnostic_id(id), "[redacted]");
    }
}
