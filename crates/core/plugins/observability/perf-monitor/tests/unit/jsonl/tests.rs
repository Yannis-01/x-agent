//! JSONL 写入器的单元测试：追加、轮转、大小查询与三重清理。期望值来自 old_perf.md §8。

use crate::events::{PerfEvent, build_sample};
use crate::jsonl::{FileEntry, JsonlWriter, cleanup_plan, run_cleanup_once};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

fn writer(dir: &Path, max_file_bytes: u64) -> JsonlWriter {
    JsonlWriter::new(dir.join("4321.jsonl"), max_file_bytes)
}

fn mark(name: &str) -> PerfEvent {
    let _ = name;
    build_sample(1000.0, 4321, 100, 0)
}

/// UT for append and size
/// # Brief
/// Append two events and check the JSONL lines and the reported size.
#[test]
fn ut_append_writes_jsonl_lines() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let writer = writer(directory.path(), u64::MAX);
    writer.append(&mark("first")).expect("first append");
    writer.append(&mark("second")).expect("second append");
    let text =
        std::fs::read_to_string(directory.path().join("4321.jsonl")).expect("the log file exists");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(2, lines.len());
    for line in lines {
        let value: serde_json::Value = serde_json::from_str(line).expect("each line is JSON");
        assert_eq!(Some(&serde_json::json!("sample")), value.get("type"));
    }
    assert_eq!(text.len() as u64, writer.size_bytes());
}

/// UT for the reported size of a missing file
/// # Brief
/// Ask for the size of a path that was never written; zero is reported.
#[test]
fn ut_size_of_missing_file_is_zero() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let writer = writer(directory.path(), u64::MAX);
    assert_eq!(0, writer.size_bytes());
}

/// UT for rotation at the threshold
/// # Brief
/// Append until the main file passes the threshold; the content moves to the rotated file
/// and the main file restarts empty.
#[test]
fn ut_rotation_moves_content_to_the_rotated_file() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    // 一行 sample 事件约 155 字节；阈值 300 字节让第二次追加后触发轮转。
    let writer = writer(directory.path(), 300);
    writer.append(&mark("first")).expect("first append");
    assert!(!directory.path().join("4321_1.jsonl").exists());
    writer.append(&mark("second")).expect("second append");
    let rotated = std::fs::read_to_string(directory.path().join("4321_1.jsonl"))
        .expect("the rotated file exists after crossing the threshold");
    assert_eq!(2, rotated.lines().count());
    assert_eq!(0, writer.size_bytes());
}

/// UT for continued appends after rotation
/// # Brief
/// Append again after a rotation; the main file carries only the new events.
#[test]
fn ut_appends_after_rotation_go_to_the_new_main_file() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let writer = writer(directory.path(), 300);
    writer.append(&mark("first")).expect("first append");
    writer.append(&mark("second")).expect("second append triggers rotation");
    writer.append(&mark("third")).expect("third append");
    let text =
        std::fs::read_to_string(directory.path().join("4321.jsonl")).expect("the main file exists");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(1, lines.len());
}

/// UT for a sample event append
/// # Brief
/// Append a sample event and check the serialized line.
#[test]
fn ut_append_accepts_sample_events() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let writer = writer(directory.path(), u64::MAX);
    writer
        .append(&build_sample(1734777600000.0, 4321, 134217728, 12))
        .expect("append");
    let text =
        std::fs::read_to_string(directory.path().join("4321.jsonl")).expect("the log file exists");
    let value: serde_json::Value = serde_json::from_str(text.trim_end()).expect("valid JSON");
    assert_eq!(Some(&serde_json::json!("sample")), value.get("type"));
}

fn entry(name: &str, age: Duration, now: SystemTime) -> FileEntry {
    FileEntry {
        path: PathBuf::from(format!("/perf/{name}")),
        modified: now.checked_sub(age).expect("a representable instant"),
    }
}

/// UT for the cleanup plan
/// # Brief
/// Feed synthetic entries for the three rules and the active-file exemption.
#[test]
fn ut_cleanup_plan_applies_the_three_rules() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let active = PathBuf::from("/perf/4321.jsonl");
    let entries = vec![
        entry("fresh.jsonl", Duration::from_secs(60), now),
        entry("idle_2h.jsonl", Duration::from_secs(2 * 3600), now),
        entry("ancient_8d.jsonl", Duration::from_secs(8 * 86_400), now),
        entry("4321.jsonl", Duration::from_secs(30 * 86_400), now),
    ];
    let mut plan = cleanup_plan(now, entries, &active);
    plan.sort();
    let mut expected = vec![
        PathBuf::from("/perf/idle_2h.jsonl"),
        PathBuf::from("/perf/ancient_8d.jsonl"),
    ];
    expected.sort();
    assert_eq!(expected, plan);
}

/// UT for the two-hundred-file cap
/// # Brief
/// Feed 202 fresh entries; only the two oldest leave the plan.
#[test]
fn ut_cleanup_plan_caps_the_file_count_at_200() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let active = PathBuf::from("/perf/4321.jsonl");
    let entries: Vec<FileEntry> = (0..202u32)
        .map(|index| {
            entry(
                &format!("f{index:03}.jsonl"),
                Duration::from_secs(100 - u64::from(index) / 3),
                now,
            )
        })
        .collect();
    let plan = cleanup_plan(now, entries, &active);
    assert_eq!(2, plan.len());
}

/// UT for the non-jsonl guard
/// # Brief
/// Files without the jsonl extension and the active file survive the plan.
#[test]
fn ut_cleanup_plan_ignores_non_jsonl_files() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let active = PathBuf::from("/perf/4321.jsonl");
    let entries = vec![
        entry("idle.txt", Duration::from_secs(2 * 86_400), now),
        entry("idle.jsonl", Duration::from_secs(2 * 86_400), now),
    ];
    let plan = cleanup_plan(now, entries, &active);
    assert_eq!(vec![PathBuf::from("/perf/idle.jsonl")], plan);
}

/// UT for one cleanup pass on a real directory
/// # Brief
/// Create 205 fresh files; one pass keeps the 200 newest and the active file.
#[test]
fn ut_run_cleanup_once_caps_the_directory_at_200_files() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let active = directory.path().join("4321.jsonl");
    std::fs::write(&active, b"active\n").expect("the active file is written");
    for index in 0..205u32 {
        std::fs::write(directory.path().join(format!("f{index:03}.jsonl")), b"x\n")
            .expect("a log file is written");
    }
    let removed = run_cleanup_once(directory.path(), &active).expect("the cleanup pass runs");
    assert_eq!(5, removed);
    assert!(active.exists());
    let count = std::fs::read_dir(directory.path())
        .expect("the directory is readable")
        .count();
    assert_eq!(201, count);
}

/// UT for the periodic cleanup task
/// # Brief
/// Start the cleanup task over a directory with 205 files; the first pass runs immediately,
/// and the task ends after the stop signal.
#[tokio::test]
async fn ut_start_cleanup_runs_once_immediately_and_stops() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let active = directory.path().join("4321.jsonl");
    std::fs::write(&active, b"active\n").expect("the active file is written");
    for index in 0..205u32 {
        std::fs::write(directory.path().join(format!("f{index:03}.jsonl")), b"x\n")
            .expect("a log file is written");
    }
    let writer = JsonlWriter::new(active.clone(), u64::MAX);
    let (stop, stop_receiver) = tokio::sync::watch::channel(false);
    let handle = writer.start_cleanup(stop_receiver);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let count = std::fs::read_dir(directory.path())
            .expect("the directory is readable")
            .count();
        if count == 201 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the first pass ran");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stop.send_replace(true);
    handle.await.expect("the cleanup task ends");
    let count = std::fs::read_dir(directory.path())
        .expect("the directory is readable")
        .count();
    assert_eq!(201, count);
}

/// UT for the default directory creation
/// # Brief
/// A writer whose parent directories do not exist yet creates them on
/// construction; the first append succeeds.
#[test]
fn ut_append_creates_missing_parent_directories() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let nested = directory.path().join("perf").join("deep");
    let writer = JsonlWriter::new(nested.join("4321.jsonl"), u64::MAX);
    writer.append(&mark("first")).expect("append succeeds into the created directory");
    assert!(nested.join("4321.jsonl").exists());
    assert!(writer.size_bytes() > 0);
}
