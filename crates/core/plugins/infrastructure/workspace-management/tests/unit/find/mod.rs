//! 遍历层的停止、超时和根目录错误，以及过滤目录的归一化。
use super::{FindCancellation, FindError, scan};
use std::time::{Duration, Instant};

fn search(
    root: &std::path::Path,
    dirs: &[String],
    deadline: Instant,
    cancelled: FindCancellation,
) -> Result<Vec<String>, FindError> {
    scan::search(root, "note", dirs, 10, deadline, cancelled)
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

#[test]
fn a_cancelled_search_stops_before_reading_entries() {
    let root = tempfile::tempdir().expect("root");
    std::fs::write(root.path().join("note.txt"), "").expect("file");
    let cancelled = FindCancellation::default();
    cancelled.cancel();

    assert_eq!(
        search(root.path(), &[], deadline(), FindCancellation::default()),
        Ok(vec!["note.txt".to_owned()]),
        "an uncancelled search finds the file"
    );
    assert_eq!(
        search(root.path(), &[], deadline(), cancelled),
        Err(FindError::Unavailable)
    );
}

#[test]
fn a_search_past_its_deadline_times_out() {
    let root = tempfile::tempdir().expect("root");
    std::fs::write(root.path().join("note.txt"), "").expect("file");
    let expired = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("an earlier instant");

    assert_eq!(
        search(root.path(), &[], expired, FindCancellation::default()),
        Err(FindError::Timeout)
    );
}

#[test]
fn a_missing_root_fails_instead_of_reporting_no_matches() {
    let parent = tempfile::tempdir().expect("parent");
    let missing = parent.path().join("missing");

    assert_eq!(
        search(&missing, &[], deadline(), FindCancellation::default()),
        Err(FindError::WalkFailed)
    );
}

#[test]
fn blank_filter_directories_do_not_filter() {
    let root = tempfile::tempdir().expect("root");
    std::fs::create_dir(root.path().join("src")).expect("directory");
    std::fs::write(root.path().join("src/note.txt"), "").expect("file");
    let dirs = vec![String::from("  "), String::from("/")];

    let paths =
        search(root.path(), &dirs, deadline(), FindCancellation::default()).expect("searched");

    assert_eq!(paths, ["src/note.txt"]);
}
