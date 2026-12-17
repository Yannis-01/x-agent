//! `--inspector` is consumed before command dispatch and never leaks to the TUI.

use super::parse_inspector;
use std::ffi::OsString;

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

#[test]
fn separate_and_equals_forms_select_the_port() {
    let (port, rest) = parse_inspector(args(&["--inspector", "9876", "serve"])).unwrap();
    assert_eq!(port, Some(9876));
    assert_eq!(rest, args(&["serve"]));

    let (port, rest) = parse_inspector(args(&["--inspector=9877"])).unwrap();
    assert_eq!(port, Some(9877));
    assert!(rest.is_empty());
}

#[test]
fn values_after_the_separator_are_left_for_the_terminal() {
    let (port, rest) = parse_inspector(args(&["--", "--inspector", "7"])).unwrap();
    assert_eq!(port, None);
    assert_eq!(rest, args(&["--", "--inspector", "7"]));
}

#[test]
fn missing_zero_duplicate_and_invalid_values_are_rejected() {
    for invalid in [
        vec!["--inspector"],
        vec!["--inspector", "0"],
        vec!["--inspector", "70000"],
        vec!["--inspector", "9876", "--inspector", "9877"],
        vec!["--inspector=abc"],
    ] {
        assert!(
            parse_inspector(args(&invalid)).is_err(),
            "{invalid:?} must be rejected"
        );
    }
}
