//! Unit tests for the minimal frontmatter parser.

use crate::{AssetError, parse_frontmatter};

#[test]
fn parses_name_description_and_body() {
    let raw = "---\nname: safe-edit\ndescription: Edit safely\n---\n# Body\nText\n";
    let frontmatter = parse_frontmatter(raw).unwrap();
    assert_eq!(frontmatter.text("name"), Some("safe-edit"));
    assert_eq!(frontmatter.text("description"), Some("Edit safely"));
    assert!(frontmatter.body.contains("# Body"));
}

#[test]
fn ignores_unknown_fields_and_accepts_crlf() {
    let raw = "---\r\nname: x\r\ndescription: y\r\nunknown: value\r\n---\r\nbody\r\n";
    let frontmatter = parse_frontmatter(raw).unwrap();
    assert_eq!(frontmatter.text("name"), Some("x"));
    assert_eq!(frontmatter.text("description"), Some("y"));
}

#[test]
fn rejects_missing_or_malformed_frontmatter() {
    assert!(matches!(
        parse_frontmatter("# no frontmatter"),
        Err(AssetError::MissingFrontmatter)
    ));
    assert!(matches!(
        parse_frontmatter("---\nname: [\n---\nbody"),
        Err(AssetError::InvalidFrontmatter(_))
    ));
}

#[test]
fn empty_frontmatter_block_is_a_valid_file_without_metadata() {
    let frontmatter = parse_frontmatter("---\n---\n# Just a heading\n\nbody\n").unwrap();
    assert!(frontmatter.values.is_empty());
    assert_eq!(frontmatter.text("name"), None);
    assert!(frontmatter.body.contains("Just a heading"));
}

#[test]
fn scalar_accepts_numbers_and_bools_but_text_does_not() {
    let raw = "---\nversion: 2\nflag: true\nempty: \"\"\nlabel: v3\n---\nbody\n";
    let frontmatter = parse_frontmatter(raw).unwrap();
    // `text` is strict: only non-empty strings.
    assert_eq!(frontmatter.text("version"), None);
    assert_eq!(frontmatter.text("label"), Some("v3"));
    assert_eq!(frontmatter.text("empty"), None);
    // `scalar` is lenient for authors who write bare numbers/bools.
    assert_eq!(frontmatter.scalar("version").as_deref(), Some("2"));
    assert_eq!(frontmatter.scalar("flag").as_deref(), Some("true"));
    assert_eq!(frontmatter.scalar("label").as_deref(), Some("v3"));
    assert_eq!(frontmatter.scalar("empty"), None);
    assert_eq!(frontmatter.scalar("missing"), None);
}
