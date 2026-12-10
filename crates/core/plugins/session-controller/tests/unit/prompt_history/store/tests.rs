//! `PromptHistory` 的存储与选取：尾部窗口解析、损坏行跳过、目录归一化与排序健壮性。

use super::*;
use std::path::Path;

/// 把条目写成 JSONL；`display` 与 `timestamp` 是必填字段。
fn seed(root: &Path, entries: &[(&str, f64, Option<&str>, &str)]) {
    std::fs::create_dir_all(root).expect("create the history root");
    let mut text = String::new();
    for (display, timestamp, session_id, directory) in entries {
        let line = serde_json::json!({
            "display": display,
            "timestamp": timestamp,
            "sessionId": session_id,
            "directory": directory,
        });
        text.push_str(&line.to_string());
        text.push('\n');
    }
    std::fs::write(root.join("history.jsonl"), text).expect("write the history file");
}

fn displays(entries: &[HistoryEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.display.as_str()).collect()
}

#[test]
fn parse_entries_skips_damaged_lines() {
    let bytes = concat!(
        "{\"display\":\"kept\",\"timestamp\":1,\"directory\":\"p\"}\n",
        "not json\n",
        "{\"display\":\"missing timestamp\"}\n",
        "{\"timestamp\":2,\"directory\":\"p\"}\n",
        "{\"display\":\"also kept\",\"timestamp\":3,\"directory\":\"p\",\"pastes\":{\"1\":\"x\"}}\n",
    );
    let entries = parse_entries(bytes.as_bytes(), false);
    assert_eq!(displays(&entries), ["kept", "also kept"]);
}

#[test]
fn parse_entries_drops_the_partial_first_line() {
    let bytes = "tail-of-a-cut-line\n{\"display\":\"kept\",\"timestamp\":1}";
    // 窗口跨度标出「内容从中间开始」：首个半行必须被丢弃。
    let entries = parse_entries(bytes.as_bytes(), true);
    assert_eq!(displays(&entries), ["kept"]);
    // 没有换行说明整段都是半行，结果为空而不是把半行当条目。
    assert!(parse_entries(b"half", true).is_empty());
    // 非截断读取保留首行。
    assert_eq!(
        displays(&parse_entries(
            b"{\"display\":\"a\",\"timestamp\":0}",
            false
        )),
        ["a"]
    );
}

#[test]
fn normalize_directory_ignores_trailing_separators() {
    assert_eq!(normalize_directory("D:\\proj\\"), "D:\\proj");
    assert_eq!(normalize_directory("/home/me/proj/"), "/home/me/proj");
    assert_eq!(normalize_directory("proj"), "proj");
    // 根目录整串都是分隔符时保留原值，避免退化成空串后与无目录记录相等。
    assert_eq!(normalize_directory("/"), "/");
    assert_eq!(normalize_directory(""), "");
}

#[test]
fn select_filters_by_directory_and_prefers_the_current_session() {
    let entries = vec![
        HistoryEntry {
            display: "other-new".into(),
            timestamp: 400.0,
            session_id: Some("other".into()),
            directory: "proj".into(),
        },
        HistoryEntry {
            display: "current-old".into(),
            timestamp: 100.0,
            session_id: Some("current".into()),
            directory: "proj\\".into(),
        },
        HistoryEntry {
            display: "current-new".into(),
            timestamp: 200.0,
            session_id: Some("current".into()),
            directory: "proj".into(),
        },
        HistoryEntry {
            display: "elsewhere".into(),
            timestamp: 900.0,
            session_id: Some("current".into()),
            directory: "other-project".into(),
        },
    ];
    let selected = select(entries, "proj", Some("current"), 10);
    assert_eq!(
        displays(&selected),
        ["current-new", "current-old", "other-new"],
        "current session first, then newest first; other projects never leak in"
    );
}

#[test]
fn select_sorts_nan_timestamps_last_without_panicking() {
    let entries = vec![
        HistoryEntry {
            display: "nan".into(),
            timestamp: f64::NAN,
            session_id: None,
            directory: "proj".into(),
        },
        HistoryEntry {
            display: "positive".into(),
            timestamp: f64::INFINITY,
            session_id: None,
            directory: "proj".into(),
        },
        HistoryEntry {
            display: "finite".into(),
            timestamp: 1.0,
            session_id: None,
            directory: "proj".into(),
        },
    ];
    let selected = select(entries, "proj", None, 10);
    assert_eq!(displays(&selected), ["positive", "finite", "nan"]);
}

#[test]
fn select_truncates_to_the_limit() {
    let entries: Vec<_> = (0..5)
        .map(|index| HistoryEntry {
            display: format!("entry-{index}"),
            timestamp: f64::from(index),
            session_id: None,
            directory: "proj".into(),
        })
        .collect();
    assert!(select(entries.clone(), "proj", None, 0).is_empty());
    assert_eq!(
        displays(&select(entries, "proj", None, 2)),
        ["entry-4", "entry-3"]
    );
}

#[tokio::test]
async fn record_appends_one_parseable_line() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let history = PromptHistory::new(directory.path().join("config"));
    history
        .record(HistoryEntry::now("hello", "proj", Some("s1".into())))
        .await
        .expect("record succeeds");
    let text =
        std::fs::read_to_string(directory.path().join("config").join("history.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 1);
    let entry: HistoryEntry = serde_json::from_str(text.trim_end()).expect("line is an entry");
    assert_eq!(entry.display, "hello");
    assert_eq!(entry.session_id.as_deref(), Some("s1"));
    assert_eq!(entry.directory, "proj");
    assert!(entry.timestamp > 0.0, "the timestamp is filled in on write");

    let recent = history
        .recent("proj", Some("s1"), 10)
        .await
        .expect("read back");
    assert_eq!(displays(&recent), ["hello"]);
}

#[tokio::test]
async fn record_rejects_blank_input_without_writing() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let history = PromptHistory::new(directory.path().to_path_buf());
    let error = history
        .record(HistoryEntry::now("   ", "proj", None))
        .await
        .expect_err("blank input is refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(
        !history.path().exists(),
        "a refused entry must not create the file"
    );
}

#[tokio::test]
async fn recent_returns_empty_when_the_file_is_absent() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let history = PromptHistory::new(directory.path().to_path_buf());
    assert!(history.recent("proj", None, 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn recent_reads_a_seeded_file() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory.path();
    seed(
        root,
        &[
            ("older", 10.0, Some("s1"), "proj"),
            ("newer", 20.0, Some("s1"), "proj"),
            ("elsewhere", 30.0, None, "other"),
        ],
    );
    let history = PromptHistory::new(root.to_path_buf());
    let entries = history.recent("proj", None, 10).await.expect("read back");
    assert_eq!(displays(&entries), ["newer", "older"]);
}
