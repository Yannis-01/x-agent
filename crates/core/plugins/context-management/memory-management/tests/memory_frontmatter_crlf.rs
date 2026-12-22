//! CRLF frontmatter parsing regression for memory parsers.

use codeagent_plugin_memory_management::memory_experience::{
    build_legacy_entry, parse_experience_frontmatter,
};
use codeagent_plugin_memory_management::memory_global::{parse_frontmatter, processed_content};

#[test]
fn memory_global_frontmatter_handles_crlf() {
    let text = "---\r\ndescription: Rule desc\r\npaths: [\"src/**\"]\r\n---\r\nBODY_TEXT\r\n";
    let parsed = parse_frontmatter(text).unwrap();
    assert_eq!(parsed.description, "Rule desc");
    assert_eq!(parsed.globs.unwrap(), vec!["src/**".to_owned()]);
    assert_eq!(processed_content(text), "BODY_TEXT");
}

#[test]
fn experience_frontmatter_and_legacy_entry_handle_crlf() {
    let text = "---\r\ntitle: Rust memory leak\r\ndescription: Rust memory leak\r\ntype: experience\r\ncategory: debugging\r\nnature: pitfall\r\ntier: A\r\nqualityScore: 90\r\nkeywords: [rust, memory]\r\nproblemPatterns: [memory leak]\r\nupdated_at: \"2026-12-21T00:00:00Z\"\r\n---\r\n## 做法\r\nRestart service.\r\n";
    let parsed = parse_experience_frontmatter(text).unwrap();
    assert_eq!(parsed.title, "Rust memory leak");
    assert_eq!(
        parsed.keywords,
        vec!["rust".to_owned(), "memory".to_owned()]
    );
    let entry = build_legacy_entry("experience_test.md", text, 1_i64).unwrap();
    assert_eq!(entry.filename, "experience_test.md");
    assert_eq!(entry.title, "Rust memory leak");
}
