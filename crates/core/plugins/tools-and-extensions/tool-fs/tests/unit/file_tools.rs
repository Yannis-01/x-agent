use crate::file_workflow::{ReadPathGrants, ReadUtf8Options, expand, normalize};
use serde_json::json;

#[test]
fn normalize_collapses_dots_and_parents_and_rejects_relative() {
    let base = if cfg!(windows) { "C:\\work" } else { "/work" };
    let joined = std::path::Path::new(base).join("a/../b/./c");
    let normalized = normalize(&joined).unwrap();
    assert_eq!(normalized, std::path::Path::new(base).join("b").join("c"));
    assert!(normalize(std::path::Path::new("relative")).is_err());
}

#[test]
fn expand_uses_trusted_home_for_tilde() {
    let base = if cfg!(windows) { "C:\\work" } else { "/work" };
    let home = std::path::Path::new(base).join("home");
    let cwd = std::path::Path::new(base);
    assert_eq!(expand("~/x", cwd, Some(&home)).unwrap(), home.join("x"));
    assert!(expand("~/x", cwd, None).is_err());
    assert_eq!(expand("x", cwd, None).unwrap(), cwd.join("x"));
}

#[test]
fn grants_deny_roots_win_over_allow_roots() {
    let base = if cfg!(windows) { "C:\\work" } else { "/work" };
    let allowed = std::path::Path::new(base).join("allowed");
    let denied = allowed.join("secret");
    let grants = ReadPathGrants::new(vec![allowed.clone()], vec![denied.clone()]).unwrap();
    assert!(grants.allows(&allowed.join("file")));
    assert!(!grants.allows(&denied.join("file")));
    assert!(!grants.allows(&std::path::Path::new(base).join("other")));
    assert!(ReadPathGrants::new(vec![std::path::PathBuf::from("relative")], vec![]).is_err());
}

#[test]
fn read_options_validate_bounds() {
    let base = std::path::PathBuf::from(if cfg!(windows) { "C:\\work" } else { "/work" });
    let mut options = ReadUtf8Options::new(
        base.clone(),
        ReadPathGrants::new(vec![base], vec![]).unwrap(),
    );
    assert!(options.validate().is_ok());
    options.max_output_tokens = 0;
    assert!(options.validate().is_err());
    options.max_output_tokens = 25_000;
    options.main_cwd = std::path::PathBuf::from("relative");
    assert!(options.validate().is_err());
}

#[test]
fn read_rewrite_normalizes_path_and_defaults_pagination() {
    let base = std::path::PathBuf::from(if cfg!(windows) { "C:\\work" } else { "/work" });
    let options = ReadUtf8Options::new(
        base.clone(),
        ReadPathGrants::new(vec![base.clone()], vec![]).unwrap(),
    );
    let value = crate::read_utf8::rewrite(
        json!({"file_path": "./a/b.txt", "offset": 2.0, "limit": 5}),
        &options,
    )
    .unwrap();
    assert_eq!(
        value["file_path"],
        base.join("a").join("b.txt").to_str().unwrap()
    );
    assert_eq!(value["offset"], 2);
    assert_eq!(value["limit"], 5);
    let default = crate::read_utf8::rewrite(json!({"file_path": "./a"}), &options).unwrap();
    assert_eq!(default["offset"], 1);
    assert_eq!(default["limit"], crate::READ_DEFAULT_LINES);
    assert!(crate::read_utf8::rewrite(json!({"file_path": "./a", "offset": 0}), &options).is_err());
}

#[test]
fn write_rewrite_converts_crlf_to_lf_and_freezes_overwrite() {
    let base = std::path::PathBuf::from(if cfg!(windows) { "C:\\work" } else { "/work" });
    let options = crate::WriteOptions::new(
        base.clone(),
        crate::WritePathGrants::new(vec![base], vec![]).unwrap(),
    );
    let value = crate::write::rewrite(
        json!({"file_path": "./a.txt", "content": "x\r\ny\rz", "overwrite": true}),
        &options,
    )
    .unwrap();
    assert_eq!(value["content"], "x\ny\nz");
    assert_eq!(value["overwrite"], true);
    let created =
        crate::write::rewrite(json!({"file_path": "./a.txt", "content": "x"}), &options).unwrap();
    assert!(created.get("overwrite").is_none());
}

#[test]
fn edit_apply_counts_and_replaces() {
    assert_eq!(
        crate::edit::apply("a b c", "b", "x", false).unwrap(),
        ("a x c".to_owned(), 1)
    );
    assert!(crate::edit::apply("a b a", "a", "x", false).is_err());
    assert_eq!(
        crate::edit::apply("a b a", "a", "x", true).unwrap(),
        ("x b x".to_owned(), 2)
    );
    assert!(crate::edit::apply("a b", "c", "x", false).is_err());
    assert!(crate::edit::apply("a b", "", "x", false).is_err());
}
