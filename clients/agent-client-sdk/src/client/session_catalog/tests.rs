use super::*;

#[test]
fn a_terminal_page_explicitly_returns_a_null_continuation() {
    assert!(serde_json::from_str::<SessionCatalogPage>(r#"{"sessions":[]}"#).is_err());
    assert!(
        serde_json::from_str::<SessionCatalogPage>(r#"{"sessions":[],"next_after":null}"#).is_ok()
    );
}
