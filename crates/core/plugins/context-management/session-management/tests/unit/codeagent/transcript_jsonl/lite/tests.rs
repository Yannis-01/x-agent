use super::*;
use serde_json::json;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// 2026-01-01T00:00:00Z 的 epoch 毫秒（手工换算，不经被测代码）。
const DAY_MS: u64 = 1_767_225_600_000;

/// 固定的 UUID 形状会话 ID；字母序 A < B < C < D。
const SESSION_A: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6b";
const SESSION_B: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6c";
const SESSION_C: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6d";
const SESSION_D: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6e";

/// `2026-01-01T00:00:{second}Z` 的 epoch 毫秒（`second ≤ 59`）。
fn at(second: u64) -> u64 {
    DAY_MS + second * 1_000
}

/// `2026-01-01T00:00:{second}Z` 的 ISO 8601 字面量（`second ≤ 59`）。
fn iso(second: u64) -> String {
    format!("2026-01-01T00:00:{second:02}Z")
}

/// 把值编码为一行（紧凑 JSON + `\n`）。
fn line(value: serde_json::Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    bytes
}

/// 一条带链字段的消息行；`timestamp` 为 `None` 时没有该字段，`message` 原样放入。
fn message_line(
    disk_type: &str,
    n: usize,
    timestamp: Option<&str>,
    message: serde_json::Value,
) -> Vec<u8> {
    let mut value = json!({
        "type": disk_type,
        "uuid": format!("u-{n}"),
        "parentUuid": null,
        "isSidechain": false,
        "cwd": "/w",
        "userType": "external",
        "version": "1",
        "message": message,
    });
    if let Some(timestamp) = timestamp {
        value["timestamp"] = json!(timestamp);
    }
    line(value)
}

/// 一条 `user` 行，`message.content` 为字符串 `text`。
fn user_line(n: usize, text: &str, timestamp: Option<&str>) -> Vec<u8> {
    message_line("user", n, timestamp, json!({"content": text}))
}

/// 一条 `assistant` 行。
fn assistant_line(n: usize, timestamp: Option<&str>) -> Vec<u8> {
    message_line(
        "assistant",
        n,
        timestamp,
        json!({"content": [{"type": "text", "text": "ok"}]}),
    )
}

/// 直接按设计稿拼出 `{config_home}/projects/{project}/{name}`，不经过被测代码。
fn file_in(config_home: &Path, project: &str, name: &str) -> PathBuf {
    config_home.join("projects").join(project).join(name)
}

/// 写入文件（含父目录），返回路径。
fn write_file(path: &Path, bytes: impl AsRef<[u8]>) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    path.to_path_buf()
}

/// 写入文件并把 mtime 固定为 `modified`（不依赖文件系统时钟精度）；Windows 上 `set_times`
/// 需要写权限的句柄。
fn write_file_with_mtime(path: &Path, bytes: impl AsRef<[u8]>, modified: Duration) -> PathBuf {
    write_file(path, bytes);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + modified))
        .unwrap();
    path.to_path_buf()
}

fn session_ids(summaries: &[TranscriptSummary]) -> Vec<&str> {
    summaries
        .iter()
        .map(|summary| summary.session_id.as_str())
        .collect()
}

fn by_id<'a>(summaries: &'a [TranscriptSummary], id: &str) -> &'a TranscriptSummary {
    summaries
        .iter()
        .find(|summary| summary.session_id.as_str() == id)
        .unwrap_or_else(|| panic!("no summary for {id}"))
}

/// 断言结果是 `session_id` 置空、`reason` 非空的 `IoError`。
fn assert_io_error_without_session(result: Result<Vec<TranscriptSummary>, TranscriptError>) {
    match result {
        Err(TranscriptError::IoError { session_id, reason }) => {
            assert_eq!(session_id, "");
            assert!(!reason.is_empty(), "reason should describe the failure");
        }
        other => panic!("expected IoError, got {other:?}"),
    }
}

/// 两个项目目录、三个会话：A（项目 `D--work`，updated 20s，2 条消息）、B（项目 `C--other`，
/// updated 50s，3 条消息）、C（项目 `D--work`，updated 59s，2 条消息）。返回三个文件路径。
fn three_sessions(config_home: &Path) -> [PathBuf; 3] {
    [
        write_file(
            &file_in(config_home, "D--work", &format!("{SESSION_A}.v2.jsonl")),
            [
                user_line(1, "first a", Some(&iso(10))),
                assistant_line(2, Some(&iso(20))),
            ]
            .concat(),
        ),
        write_file(
            &file_in(config_home, "C--other", &format!("{SESSION_B}.v2.jsonl")),
            [
                user_line(1, "first b", Some(&iso(30))),
                assistant_line(2, Some(&iso(40))),
                user_line(3, "again b", Some(&iso(50))),
            ]
            .concat(),
        ),
        write_file(
            &file_in(config_home, "D--work", &format!("{SESSION_C}.v2.jsonl")),
            [
                user_line(1, "first c", Some(&iso(5))),
                assistant_line(2, Some(&iso(59))),
            ]
            .concat(),
        ),
    ]
}

#[test]
fn scan_summaries_future_is_send() {
    fn assert_send<T: Send>(_: &T) {}
    let layout = Layout::new(Path::new("/cfg"));
    assert_send(&scan_summaries(&layout, None));
}

#[tokio::test]
async fn scan_missing_projects_root_returns_empty() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    assert!(scan_summaries(&layout, None).await.unwrap().is_empty());
    assert!(scan_summaries(&layout, Some(3)).await.unwrap().is_empty());

    // 连 config_home 本身都不存在：同样是空，而不是错误。
    let layout = Layout::new(config_home.path().join("no").join("such").join("home"));
    assert!(scan_summaries(&layout, None).await.unwrap().is_empty());
}

#[tokio::test]
async fn scan_returns_io_error_when_projects_root_is_a_file() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    write_file(&config_home.path().join("projects"), b"not a directory");
    assert_io_error_without_session(scan_summaries(&layout, None).await);
}

#[tokio::test]
async fn scan_returns_summaries_newest_first_across_projects() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let [a, b, c] = three_sessions(config_home.path());

    let summaries = scan_summaries(&layout, None).await.unwrap();
    assert_eq!(
        session_ids(&summaries),
        vec![SESSION_C, SESSION_B, SESSION_A]
    );

    let file_size = |path: &Path| fs::metadata(path).unwrap().len();
    let [c_row, b_row, a_row] = summaries.as_slice() else {
        panic!("expected exactly three summaries");
    };
    assert_eq!(c_row.session_id.as_str(), SESSION_C);
    assert_eq!(c_row.file_size, file_size(&c));
    assert_eq!(c_row.message_count, 2);
    assert_eq!(c_row.first_prompt, None);
    assert_eq!(c_row.created_at, at(5));
    assert_eq!(c_row.updated_at, at(59));

    assert_eq!(b_row.session_id.as_str(), SESSION_B);
    assert_eq!(b_row.file_size, file_size(&b));
    assert_eq!(b_row.message_count, 3);
    assert_eq!(b_row.first_prompt, None);
    assert_eq!(b_row.created_at, at(30));
    assert_eq!(b_row.updated_at, at(50));

    assert_eq!(a_row.session_id.as_str(), SESSION_A);
    assert_eq!(a_row.file_size, file_size(&a));
    assert_eq!(a_row.message_count, 2);
    assert_eq!(a_row.first_prompt, None);
    assert_eq!(a_row.created_at, at(10));
    assert_eq!(a_row.updated_at, at(20));
}

#[tokio::test]
async fn scan_applies_limit() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    three_sessions(config_home.path());

    // limit 在排序之后截断：保留的是最新的那几条。
    assert_eq!(
        session_ids(&scan_summaries(&layout, Some(2)).await.unwrap()),
        vec![SESSION_C, SESSION_B]
    );
    assert_eq!(
        session_ids(&scan_summaries(&layout, Some(1)).await.unwrap()),
        vec![SESSION_C]
    );
    assert!(scan_summaries(&layout, Some(0)).await.unwrap().is_empty());
    // limit 大于总数 → 全部返回。
    assert_eq!(
        session_ids(&scan_summaries(&layout, Some(10)).await.unwrap()),
        vec![SESSION_C, SESSION_B, SESSION_A]
    );
}

#[tokio::test]
async fn scan_breaks_updated_at_ties_by_session_id_ascending() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    // 三个会话 updated_at 相同。文件名就是会话 ID，同一目录内按名字遍历的顺序恒等于字母序，
    // 所以把目录名反过来放：按名字遍历得到 C、B、A，期望结果必须是 A、B、C。
    write_file(
        &file_in(config_home.path(), "aaa", &format!("{SESSION_C}.v2.jsonl")),
        user_line(1, "c", Some(&iso(30))),
    );
    write_file(
        &file_in(config_home.path(), "mmm", &format!("{SESSION_B}.v2.jsonl")),
        user_line(1, "b", Some(&iso(30))),
    );
    write_file(
        &file_in(config_home.path(), "zzz", &format!("{SESSION_A}.v2.jsonl")),
        user_line(1, "a", Some(&iso(30))),
    );
    assert_eq!(
        session_ids(&scan_summaries(&layout, None).await.unwrap()),
        vec![SESSION_A, SESSION_B, SESSION_C]
    );
}

#[tokio::test]
async fn scan_counts_messages_exactly_even_beyond_tail_window() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    // 3000 条消息：1 user（带首个时间戳）+ 2996 assistant（无时间戳）+ 1 system（无 subtype）
    // + 1 attachment + 1 assistant（带末个时间戳）；另有 1 条 compact_boundary、1 条 summary
    // （尾部元数据）、1 条坏行、1 条空行——都不计数。总大小远超 64KB。
    let mut bytes = user_line(1, "first", Some(&iso(10)));
    bytes.extend(line(
        json!({"type": "system", "subtype": "compact_boundary", "uuid": "cb-1"}),
    ));
    for n in 2..=2997 {
        bytes.extend(assistant_line(n, None));
    }
    bytes.extend(line(
        json!({"type": "system", "uuid": "s-1", "message": {"content": "sys"}}),
    ));
    bytes.extend(line(json!({"type": "attachment", "uuid": "t-1", "subtype": "date_change", "content": "2026-12-08"})));
    bytes.extend(b"{broken json\n\n");
    bytes.extend(assistant_line(2998, Some(&iso(59))));
    bytes.extend(line(
        json!({"type": "summary", "leafUuid": "u-2998", "summary": "tail metadata"}),
    ));
    // 总大小远超 64KB。
    assert!(bytes.len() as u64 > 64 * 1024);
    let path = write_file(
        &file_in(config_home.path(), "p", &format!("{SESSION_A}.v2.jsonl")),
        &bytes,
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let [summary] = summaries.as_slice() else {
        panic!("expected exactly one summary");
    };
    assert_eq!(summary.session_id.as_str(), SESSION_A);
    assert_eq!(summary.file_size, bytes.len() as u64);
    assert_eq!(fs::metadata(&path).unwrap().len(), bytes.len() as u64);
    assert_eq!(summary.message_count, 3000);
    // created_at / updated_at 来自首 / 末个可解析时间戳（末行 summary 没有时间戳，被跳过）。
    assert_eq!(summary.created_at, at(10));
    assert_eq!(summary.updated_at, at(59));
    assert_eq!(summary.first_prompt, None);
}

#[tokio::test]
async fn scan_skips_corrupt_and_unusable_names() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let p = |name: &str| file_in(config_home.path(), "p", name);

    // 文件名的主干不能当文件名（结尾是点）：即使内容合法也跳过。
    write_file(&p("notes..v2.jsonl"), user_line(1, "notes", None));
    // 文件名合法但内容损坏（非空却无一行可解析）：跳过。
    write_file(
        &p(&format!("{SESSION_A}.v2.jsonl")),
        b"{broken json\n{\"type\":\"nope\"}\n\n   \n",
    );
    // 扩展名不是 .v2.jsonl / 是目录：跳过。
    write_file(&p(&format!("{SESSION_B}.txt")), user_line(1, "txt", None));
    fs::create_dir_all(p(&format!("{SESSION_C}.v2.jsonl"))).unwrap();
    // 唯一合法的会话。
    write_file(
        &p(&format!("{SESSION_D}.v2.jsonl")),
        user_line(1, "ok", None),
    );

    assert_eq!(
        session_ids(&scan_summaries(&layout, None).await.unwrap()),
        vec![SESSION_D]
    );
}

#[tokio::test]
async fn scan_lists_an_empty_session_file_with_zero_messages() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    // 空文件是尚未写入任何条目的会话：列出，0 条消息，时间戳取 mtime。
    let path = file_in(config_home.path(), "p", &format!("{SESSION_A}.v2.jsonl"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    File::create(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_millis(at(15))))
        .unwrap();

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let [summary] = summaries.as_slice() else {
        panic!("expected exactly one summary");
    };
    assert_eq!(summary.session_id.as_str(), SESSION_A);
    assert_eq!(summary.file_size, 0);
    assert_eq!(summary.message_count, 0);
    assert_eq!(summary.first_prompt, None);
    assert_eq!((summary.created_at, summary.updated_at), (at(15), at(15)));
}

#[tokio::test]
async fn scan_falls_back_to_file_mtime_when_no_timestamp_is_parseable() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let p = |id: &str| file_in(config_home.path(), "p", &format!("{id}.v2.jsonl"));
    let mtime = Duration::from_millis(1_700_000_000_000);

    // A：时间戳缺失 / 为 null / 无法解析 → created_at = updated_at = mtime（2023 年）。
    write_file_with_mtime(
        &p(SESSION_A),
        [
            line(json!({"type": "user", "uuid": "u-1", "message": {"content": "a"}})),
            line(json!({"type": "user", "uuid": "u-2", "timestamp": null, "message": {"content": "a"}})),
            line(json!({"type": "user", "uuid": "u-3", "timestamp": "yesterday", "message": {"content": "a"}})),
        ]
        .concat(),
        mtime,
    );
    // B：有时间戳时不用 mtime（mtime 故意设成 2023 年，条目时间戳是 2026 年）；首 / 末取的是
    //    首 / 末**可解析**的时间戳，其后没有时间戳的行被跳过。
    write_file_with_mtime(
        &p(SESSION_B),
        [
            user_line(1, "b", Some(&iso(20))),
            user_line(2, "b", None),
            assistant_line(3, Some(&iso(40))),
            user_line(4, "b", None),
        ]
        .concat(),
        mtime,
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let a = by_id(&summaries, SESSION_A);
    assert_eq!(
        (a.created_at, a.updated_at),
        (1_700_000_000_000, 1_700_000_000_000)
    );
    let b = by_id(&summaries, SESSION_B);
    assert_eq!((b.created_at, b.updated_at), (at(20), at(40)));
    // B（2026）排在 A（2023）之前。
    assert_eq!(session_ids(&summaries), vec![SESSION_B, SESSION_A]);
}

#[tokio::test]
async fn scan_ignores_non_project_entries_and_nested_directories() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());

    // projects/ 下的普通文件不是项目目录。
    write_file(
        &config_home.path().join("projects").join("README"),
        user_line(1, "readme", None),
    );
    // 子代理转录与更深层级里的文件不匹配 projects/*/*.v2.jsonl。
    write_file(
        &file_in(config_home.path(), "p", SESSION_A)
            .join("subagents")
            .join("agent-a1b2-.v2.jsonl"),
        user_line(1, "agent", None),
    );
    write_file(
        &file_in(config_home.path(), "p", "nested").join(format!("{SESSION_B}.v2.jsonl")),
        user_line(1, "nested", None),
    );
    // 只有 projects/{project}/{uuid}.v2.jsonl 被列出。
    write_file(
        &file_in(config_home.path(), "p", &format!("{SESSION_C}.v2.jsonl")),
        user_line(1, "session", None),
    );

    assert_eq!(
        session_ids(&scan_summaries(&layout, None).await.unwrap()),
        vec![SESSION_C]
    );
}

#[test]
fn count_file_counts_every_parsed_line_including_unterminated_and_long_ones() {
    // 单行 300KB：`read_until` 读进复用缓冲，不受行长限制。
    let mut bytes = format!(
        "{{\"type\":\"user\",\"uuid\":\"u-1\",\"timestamp\":\"{}\",\"message\":{{\"content\":\"{}\"}}}}\n",
        iso(5),
        "x".repeat(300 * 1024)
    )
    .into_bytes();
    bytes.extend_from_slice(b"\n{broken\n");
    bytes.extend_from_slice(
        format!(
            "{{\"type\":\"summary\",\"leafUuid\":\"s\",\"timestamp\":\"{}\"}}\n",
            iso(10)
        )
        .as_bytes(),
    );
    // 末行没有 `\n` 但本身是合法 JSON：按一行计（`read_until` 语义），时间戳也算末个。
    bytes.extend_from_slice(
        format!(
            "{{\"type\":\"assistant\",\"uuid\":\"a-1\",\"timestamp\":\"{}\"}}",
            iso(15)
        )
        .as_bytes(),
    );
    // 含非法 UTF-8 的行只是解析失败不计数，不会让读取出错。
    bytes.extend_from_slice(b"\n{\"type\":\"user\",\"uuid\":\"\xff\xfe\"}\n");

    assert_eq!(
        count_file(&mut bytes.as_slice()).unwrap(),
        FileStats {
            records: 3,
            messages: 2,
            first_timestamp: Some(at(5)),
            last_timestamp: Some(at(15)),
        }
    );
}

#[tokio::test]
async fn timestamps_come_from_the_whole_file_even_when_the_last_line_exceeds_the_window() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    // 首行短（ts 10s）；末行是一条 > 64KB 的消息（ts 40s）。时间戳必须来自读完整个末行的
    // 尾行回扫；mtime 故意设成 2023 年，退到 mtime 会被发现。
    let giant = message_line(
        "assistant",
        2,
        Some(&iso(40)),
        json!({"content": [{"type": "text", "text": "x".repeat(200 * 1024)}]}),
    );
    let bytes = [user_line(1, "first", Some(&iso(10))), giant].concat();
    assert!(bytes.len() as u64 > 64 * 1024);
    let path = write_file_with_mtime(
        &file_in(config_home.path(), "p", &format!("{SESSION_A}.v2.jsonl")),
        &bytes,
        Duration::from_millis(1_700_000_000_000),
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let [summary] = summaries.as_slice() else {
        panic!("expected exactly one summary");
    };
    assert_eq!((summary.created_at, summary.updated_at), (at(10), at(40)));
    assert_eq!(summary.message_count, 2);
    assert_eq!(summary.first_prompt, None);
    assert_eq!(summary.file_size, fs::metadata(&path).unwrap().len());
}

#[tokio::test]
async fn timestamps_follow_file_order_not_min_or_max() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    // 时间戳序列 30、10、50、20：created_at 取首个（30，不是最小值 10），updated_at 取末个
    // （20，不是最大值 50）——「首 / 末」指文件顺序。
    write_file(
        &file_in(config_home.path(), "p", &format!("{SESSION_A}.v2.jsonl")),
        [
            user_line(1, "a", Some(&iso(30))),
            assistant_line(2, Some(&iso(10))),
            user_line(3, "b", Some(&iso(50))),
            line(
                json!({"type": "summary", "leafUuid": "u-3", "summary": "s", "timestamp": iso(20)}),
            ),
        ]
        .concat(),
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let [summary] = summaries.as_slice() else {
        panic!("expected exactly one summary");
    };
    assert_eq!((summary.created_at, summary.updated_at), (at(30), at(20)));
}

// ---- 子代理会话扫描（路径即关系） ----

/// 子代理会话的转录路径：`{project}/{parent}/subagents/agent-{child}.v2.jsonl`。
fn sub_session_file(config_home: &Path, project: &str, parent: &str, child: &str) -> PathBuf {
    file_in(
        config_home,
        project,
        &format!("{parent}/subagents/agent-{child}.v2.jsonl"),
    )
}

fn sub_session_ids(listed: &[SubSessionSummary]) -> Vec<(&str, &str)> {
    listed
        .iter()
        .map(|item| {
            (
                item.parent_session_id.as_str(),
                item.summary.session_id.as_str(),
            )
        })
        .collect()
}

#[tokio::test]
async fn scan_sub_summaries_lists_every_transcript_under_a_subagents_directory() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    // 只要转录落在 `{父会话}/subagents/` 下就是子会话，父会话 ID 就是那个目录名。
    write_file(
        &sub_session_file(config_home.path(), "D--work", SESSION_A, SESSION_B),
        [
            user_line(1, "child task", Some(&iso(10))),
            assistant_line(2, Some(&iso(11))),
        ]
        .concat(),
    );
    write_file(
        &sub_session_file(config_home.path(), "C--other", SESSION_C, SESSION_D),
        [user_line(1, "another", Some(&iso(20)))].concat(),
    );
    // 主会话文件与 `subagents/` 里的旁路元数据都不算子会话。
    write_file(
        &file_in(
            config_home.path(),
            "D--work",
            &format!("{SESSION_A}.v2.jsonl"),
        ),
        [user_line(1, "parent", Some(&iso(30)))].concat(),
    );
    write_file(
        &file_in(
            config_home.path(),
            "D--work",
            &format!("{SESSION_A}/subagents/agent-{SESSION_C}.meta.json"),
        ),
        b"{}",
    );

    let listed = scan_sub_summaries(&layout, None, None).await.unwrap();
    assert_eq!(
        sub_session_ids(&listed),
        [(SESSION_C, SESSION_D), (SESSION_A, SESSION_B)]
    );
    let child = &listed[1].summary;
    assert_eq!(child.message_count, 2);
    assert_eq!(child.first_prompt, None);
    assert_eq!((child.created_at, child.updated_at), (at(10), at(11)));
}

#[tokio::test]
async fn scan_sub_summaries_skips_names_that_are_not_usable_session_ids() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    write_file(
        &file_in(
            config_home.path(),
            "D--work",
            &format!("{SESSION_A}/subagents/agent-bad..v2.jsonl"),
        ),
        [user_line(1, "not a session", Some(&iso(10)))].concat(),
    );
    assert!(
        scan_sub_summaries(&layout, None, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn scan_sub_summaries_sorts_newest_first_and_applies_the_limit() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    write_file(
        &sub_session_file(config_home.path(), "D--work", SESSION_A, SESSION_B),
        [user_line(1, "b", Some(&iso(20)))].concat(),
    );
    write_file(
        &sub_session_file(config_home.path(), "C--other", SESSION_C, SESSION_D),
        [user_line(1, "d", Some(&iso(50)))].concat(),
    );
    assert_eq!(
        sub_session_ids(&scan_sub_summaries(&layout, None, None).await.unwrap()),
        [(SESSION_C, SESSION_D), (SESSION_A, SESSION_B)]
    );
    assert_eq!(
        sub_session_ids(&scan_sub_summaries(&layout, Some(1), None).await.unwrap()),
        [(SESSION_C, SESSION_D)]
    );
}

#[tokio::test]
async fn scan_sub_summaries_filters_by_parent_session() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    write_file(
        &sub_session_file(config_home.path(), "D--work", SESSION_A, SESSION_B),
        [user_line(1, "b", Some(&iso(20)))].concat(),
    );
    write_file(
        &sub_session_file(config_home.path(), "C--other", SESSION_C, SESSION_D),
        [user_line(1, "d", Some(&iso(50)))].concat(),
    );
    let parent = SessionId::from(SESSION_A);
    assert_eq!(
        sub_session_ids(
            &scan_sub_summaries(&layout, None, Some(&parent))
                .await
                .unwrap()
        ),
        [(SESSION_A, SESSION_B)]
    );
    let missing = SessionId::from("missing-parent");
    assert!(
        scan_sub_summaries(&layout, None, Some(&missing))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn scan_sub_summaries_is_empty_without_subagents_directories() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    write_file(
        &file_in(
            config_home.path(),
            "D--work",
            &format!("{SESSION_A}.v2.jsonl"),
        ),
        [user_line(1, "parent", Some(&iso(10)))].concat(),
    );
    std::fs::create_dir_all(file_in(
        config_home.path(),
        "D--work",
        &format!("{SESSION_B}/subagents"),
    ))
    .unwrap();
    assert!(
        scan_sub_summaries(&layout, None, None)
            .await
            .unwrap()
            .is_empty()
    );

    let missing = tempfile::tempdir().unwrap();
    let missing_layout = Layout::new(missing.path().join("nowhere"));
    assert!(
        scan_sub_summaries(&missing_layout, None, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn modern_written_lines_summarize_with_fast_count_and_match_parse() {
    use crate::codeagent::transcript_jsonl::format::encode_line;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.v2.jsonl");
    let lines = vec![
        encode_line(&json!({
            "type": "system",
            "subtype": "init",
            "uuid": "init",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "revision": 0,
            "format": 2,
            "cwd": "/w"
        })),
        encode_line(&json!({
            "type": "user",
            "uuid": "u-1",
            "timestamp": "2026-01-01T00:00:01.000Z",
            "revision": 1,
            "cwd": "D:\\work",
            "message": {"role": "user", "content": "first question"}
        })),
        encode_line(&json!({
            "type": "attachment",
            "subtype": "metadata-change/n",
            "isMute": true,
            "uuid": "m-1",
            "timestamp": "2026-01-01T00:00:02.000Z",
            "revision": 2,
            "plugin_name": "p",
            "name": "n",
            "value": "v"
        })),
        encode_line(&json!({
            "type": "user",
            "uuid": "u-2",
            "timestamp": "2026-01-01T00:00:03.000Z",
            "revision": 3,
            "cwd": "D:\\work",
            "message": {"role": "user", "content": "second question"}
        })),
        // 末尾没有换行但仍是完整 JSON 的一行：read_until 到 EOF 仍会返回它，计数语义与旧实现一致。
        b"{\"type\":\"user\",\"uuid\":\"tail\",\"revision\":4}".to_vec(),
    ];
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(&line);
    }
    fs::write(&path, bytes).unwrap();
    let session_id = SessionId::from(SESSION_A);
    let summary = scan_file(&path, &session_id).expect("summary should be produced");
    assert_eq!(summary.message_count, 3);
    assert_eq!(summary.first_prompt, None);
    assert_eq!(summary.created_at, at(0));
    assert_eq!(summary.updated_at, at(3));
}

/// 带内部累积消息数的新格式行。
fn summarized_user_line(n: usize, text: &str, second: u64, count: u64) -> Vec<u8> {
    let mut value = json!({
        "type": "user",
        "uuid": format!("u-{n}"),
        "timestamp": iso(second),
        "revision": n,
        "msg_count": count,
        "message": {"role": "user", "content": text},
    });
    if n == 0 {
        value["format"] = json!(2);
    }
    line(value)
}

#[tokio::test]
async fn tail_summary_reads_cumulative_message_count_and_latest_timestamp() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let path = write_file(
        &file_in(config_home.path(), "p", &format!("{SESSION_A}.v2.jsonl")),
        [
            summarized_user_line(0, "first", 10, 1),
            summarized_user_line(1, "second", 20, 2),
            // 末尾元数据没有时间戳：updated_at 要回退到上一条带时间戳的记录。
            line(json!({
                "type": "summary",
                "summary": "tail metadata",
                "msg_count": 2,
            })),
        ]
        .concat(),
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let [summary] = summaries.as_slice() else {
        panic!("expected exactly one summary");
    };
    assert_eq!(summary.message_count, 2);
    assert_eq!(summary.first_prompt, None);
    assert_eq!((summary.created_at, summary.updated_at), (at(10), at(20)));
    assert_eq!(summary.file_size, fs::metadata(&path).unwrap().len());
}

#[tokio::test]
async fn tail_summary_handles_chunk_boundaries_long_lines_and_no_trailing_newline() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let mut bytes = summarized_user_line(0, "first", 5, 1);
    bytes.extend(summarized_user_line(1, "middle", 10, 2));
    // 最后一行超过回扫块大小，且没有换行结尾。
    let long = "x".repeat(TAIL_READ_CHUNK_BYTES + 1024);
    let mut last = summarized_user_line(2, &long, 40, 3);
    assert_eq!(last.pop(), Some(b'\n'));
    bytes.extend(last);
    write_file(
        &file_in(config_home.path(), "p", &format!("{SESSION_A}.v2.jsonl")),
        &bytes,
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let [summary] = summaries.as_slice() else {
        panic!("expected exactly one summary");
    };
    assert_eq!(summary.message_count, 3);
    assert_eq!(summary.created_at, at(5));
    assert_eq!(summary.updated_at, at(40));
    assert_eq!(summary.first_prompt, None);
}

#[tokio::test]
async fn tail_summary_skips_corrupt_trailing_lines_and_falls_back_for_legacy_tail() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let p = |id: &str| file_in(config_home.path(), "p", &format!("{id}.v2.jsonl"));

    // 末尾有效换行后的坏行被跳过，仍用上一条新格式记录的累积值。
    write_file(
        &p(SESSION_A),
        [summarized_user_line(0, "a", 10, 1), b"{broken\n".to_vec()].concat(),
    );
    // 新格式文件尾被旧写入端追加了没有累积字段的元数据行：回退全文遍历，仍给出精确值。
    write_file(
        &p(SESSION_B),
        [
            summarized_user_line(0, "b", 20, 1),
            line(json!({"type": "summary", "summary": "legacy tail", "timestamp": iso(30)})),
        ]
        .concat(),
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    let a = by_id(&summaries, SESSION_A);
    assert_eq!(a.message_count, 1);
    assert_eq!(a.updated_at, at(10));
    let b = by_id(&summaries, SESSION_B);
    assert_eq!(b.message_count, 1);
    assert_eq!(b.updated_at, at(30));
}

#[test]
fn tail_lines_walks_newest_to_oldest_across_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.jsonl");
    // 每行长度跨块边界，末行不带换行。
    let mut bytes = Vec::new();
    for index in 0..5_u32 {
        bytes.extend_from_slice(format!("line-{index}-").as_bytes());
        bytes.extend(std::iter::repeat_n(b'y', TAIL_READ_CHUNK_BYTES / 2 + 17));
        if index < 4 {
            bytes.push(b'\n');
        }
    }
    fs::write(&path, &bytes).unwrap();
    let mut file = File::open(&path).unwrap();
    let size = file.metadata().unwrap().len();
    let mut lines = TailLines::new(&mut file, size);
    let mut seen = Vec::new();
    while let Some(line) = lines.next_line().unwrap() {
        seen.push(line);
    }
    assert_eq!(seen.len(), 5);
    for (index, line) in seen.iter().enumerate() {
        let expected = 4 - index as u32;
        assert!(line.starts_with(format!("line-{expected}-").as_bytes()));
    }
}
