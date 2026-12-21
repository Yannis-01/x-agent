fn generate(source: &str, target: &str) -> Result<String, String> {
    super::generate(source, target, &[], &[])
}

const CATALOG: &str = "domain: agent.tool
owner: agent-runtime
events:
  completed:
    version: 1
    levels: [info, error]
    attributes:
      outcome: {type: enum, values: [succeeded, failed]}
      status: {type: u16, required: false}
";

#[test]
fn output_is_stable_and_follows_the_schema() {
    let rust = generate(CATALOG, "runtime").unwrap();
    let emitted = rust.split_whitespace().collect::<String>();
    assert_eq!(emitted.matches(r#"name:"agent.tool.completed""#).count(), 2);
    assert!(rust.contains("pub enum CompletedOutcome"));
    assert!(rust.contains("Option<u16>"));
    assert!(!rust.contains("fn warn("));
    let updated = CATALOG.replace("completed:", "finished:");
    let next = generate(&updated, "runtime").unwrap();
    assert!(next.contains("agent.tool.finished"));
    assert!(!next.contains("Completed"));
    assert_eq!(rust, generate(CATALOG, "runtime").unwrap());
}

#[test]
fn rejects_broken_or_ambiguous_contracts() {
    for invalid in [
        CATALOG.replace("version: 1", "version: 0"),
        CATALOG.replace("required", "requiredd"),
        CATALOG.replace("status:", "trace_id:"),
        CATALOG.replace("status:", "outcome:"),
        CATALOG.replace("u16", "text"),
        CATALOG.replace("[info, error]", "[info, info]"),
        CATALOG.replace("[info, error]", "[bogus]"),
        CATALOG.replace("[succeeded, failed]", "[failed, failed]"),
        CATALOG.replace("agent.tool", "agent..tool"),
        format!("{CATALOG}  completed: {{version: 2, levels: [debug]}}"),
    ] {
        assert!(generate(&invalid, "runtime").is_err(), "accepted {invalid}");
    }
}

#[test]
fn context_is_owned_by_the_adapter_across_domains() {
    let second = CATALOG
        .replace("agent.tool", "agent.session")
        .replace("completed:", "ended:");
    let source = format!("{CATALOG}---\n{second}");
    let rust = super::generate(&source, "runtime", &["trace_id", "session_id"], &[]).unwrap();
    assert!(rust.contains("agent.tool.completed"));
    assert!(rust.contains("agent.session.ended"));
    assert!(rust.contains("pub trace_id:"));
    assert!(super::generate(&source, "runtime", &["outcome"], &[]).is_err());
    assert!(super::generate(&source, "runtime", &["message"], &[]).is_err());
    assert!(super::generate(&source, "runtime", &["span_id", "span_id"], &[]).is_err());
    assert!(generate(&source.replace("ended:", "completed:"), "runtime").is_err());
    assert!(generate(&source.replacen("agent-runtime", "other", 1), "runtime").is_err());
}

#[test]
fn audit_routes_are_explicit_and_checked() {
    let route = super::Route {
        domain: "agent.tool",
        target: "local_only",
        detached: true,
    };
    let routes = std::slice::from_ref(&route);
    let code = super::generate(CATALOG, "exported", &[], routes).unwrap();
    assert!(code.contains("local_only"));
    assert!(
        code.split_whitespace()
            .collect::<String>()
            .contains("parent:None")
    );
    assert!(!code.contains("exported"));
    assert!(super::generate(&CATALOG.replace("agent.tool", "unknown"), "x", &[], routes).is_err());
    let duplicate = super::Route { ..route };
    assert!(super::generate(CATALOG, "x", &[], &[route, duplicate]).is_err());
}
