use super::*;

#[test]
fn fallback_plugin_writes_resolve_the_same_session_as_axum() {
    for path in [
        "/api/v1/session/a-b",
        "/api/v2/session/a-b/abort",
        "/api/v2/session/%61%2Db/prompt_async",
        "/api/v1/session/a-b/revert",
    ] {
        assert_eq!(plugin_session_id(path).as_deref(), Some("a-b"));
    }
    assert_eq!(
        plugin_session_id("/api/v2/session/a%20b+c&d=e/abort").as_deref(),
        Some("a b+c&d=e")
    );
    assert!(plugin_session_id("/api/v2/session").is_none());
    assert!(plugin_session_id("/api/v2/work-items/a-b").is_none());
}
