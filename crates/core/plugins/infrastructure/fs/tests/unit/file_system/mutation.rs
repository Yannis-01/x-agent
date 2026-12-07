use super::*;

#[test]
fn a_replaced_source_survives_cleanup_after_the_destination_commit() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source");
    fs::write(&src, "old").unwrap();
    let target = path::resolve(&src, dir.path()).unwrap();
    let expected = stat(&target).unwrap().unwrap().version;
    fs::write(dir.path().join("destination"), "old").unwrap();
    fs::write(dir.path().join("incoming"), "new external content").unwrap();
    fs::rename(dir.path().join("incoming"), &src).unwrap();
    let dest = FsWriteOutcome {
        operation: FsWriteOperation::Create,
        before: None,
        after: "old".into(),
        version: None,
    };
    let result = finish_move(&target, &expected, dest, Some("old".into()));
    assert!(matches!(
        result.source_status,
        FsMoveSourceStatus::RemovalFailed {
            code: FsErrorCode::StaleVersion,
            ..
        }
    ));
    assert_eq!(result.destination.after, "old");
    assert_eq!(fs::read_to_string(src).unwrap(), "new external content");
    assert_eq!(
        fs::read_to_string(dir.path().join("destination")).unwrap(),
        "old"
    );
}

#[test]
fn edit_reports_ambiguity_and_preserves_mixed_line_endings() {
    let raw = "x\r\n🟦\nx\ntail";
    let mut request = FsEditRequest {
        old_string: "x".into(),
        new_string: "LONG\nNEW".into(),
        replace_all: false,
    };
    assert_eq!(
        changes::edit(raw, &request, 32).unwrap_err().code,
        FsErrorCode::AmbiguousEdit
    );
    request.replace_all = true;
    let (storage, replacements) = changes::edit(raw, &request, 64).unwrap();
    assert_eq!(storage, "LONG\r\nNEW\r\n🟦\nLONG\nNEW\ntail");
    assert_eq!(replacements, 2);
    assert_eq!(
        changes::edit(raw, &request, 5).unwrap_err().code,
        FsErrorCode::TooLarge
    );
    request.old_string = "first\nsecond\nthird\n".into();
    request.new_string = "first\nchanged\nthird\n".into();
    assert_eq!(
        changes::edit("first\r\nsecond\nthird\n", &request, 64)
            .unwrap()
            .0,
        "first\r\nchanged\nthird\n"
    );
    request.old_string.clear();
    assert_eq!(
        changes::edit(raw, &request, 64).unwrap_err().code,
        FsErrorCode::EditNotFound
    );
}

#[test]
fn patch_preserves_context_endings_inside_a_mixed_hunk() {
    let strings = |lines: &[&str]| lines.iter().map(|text| (*text).to_owned()).collect();
    let mut hunk = FsPatchHunk {
        line_number: 1,
        context: None,
        old_lines: strings(&["one", "two", "three"]),
        new_lines: strings(&["one", "changed", "three"]),
        is_end_of_file: true,
    };
    assert_eq!(
        changes::patch("one\r\ntwo\nthree\n", std::slice::from_ref(&hunk), 64).unwrap(),
        "one\r\nchanged\nthree\n"
    );
    hunk.old_lines = strings(&["alpha", "middle", "omega"]);
    hunk.new_lines = strings(&["first", "extra", "middle", "end"]);
    assert_eq!(
        changes::patch("alpha\n middle  \r\nomega\n", &[hunk], 64).unwrap(),
        "first\nextra\r\nmiddle\r\nend\n"
    );
}

#[test]
fn an_eof_hunk_cannot_reuse_an_already_consumed_line() {
    let first = FsPatchHunk {
        line_number: 2,
        context: None,
        old_lines: vec!["last".into()],
        new_lines: vec!["first change".into()],
        is_end_of_file: false,
    };
    let last = FsPatchHunk {
        line_number: 5,
        is_end_of_file: true,
        new_lines: vec!["second change".into()],
        ..first.clone()
    };
    let error = changes::patch("header\nlast\n", &[first, last], 100).unwrap_err();
    assert_eq!(error.code, FsErrorCode::PatchMismatch);
    assert!(error.message.contains("line 5"));
}

#[test]
fn patch_keeps_the_exact_endings_of_untouched_trailing_blank_lines() {
    let hunk = FsPatchHunk {
        line_number: 1,
        context: None,
        old_lines: vec!["one".into()],
        new_lines: vec!["two".into()],
        is_end_of_file: false,
    };
    for suffix in ["\n\n", "\r\n\r\n", "\r\n\n\r\n"] {
        let raw = format!("one{suffix}");
        let result = changes::patch(&raw, std::slice::from_ref(&hunk), 64).unwrap();
        assert_eq!(result, format!("two{suffix}"));
    }
}
