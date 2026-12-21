use super::*;
use serde_json::json;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// 2026-01-01T00:00:00Z 的 epoch 毫秒（手工换算，不经被测代码）。
const DAY_MS: u64 = 1_767_225_600_000;

/// 固定的 UUID 形状会话 ID；字母序 A < B < C < D < E。
const SESSION_A: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6b";
const SESSION_B: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6c";
const SESSION_C: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6d";
const SESSION_D: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6e";
const SESSION_E: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6f";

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

/// 一条 `first-prompt` 元数据行。
fn first_prompt_line(text: serde_json::Value) -> Vec<u8> {
    line(json!({"type": "first-prompt", "sessionId": "s", "firstPrompt": text}))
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
fn constants_match_the_design_values() {
    assert_eq!(TAIL_WINDOW_BYTES, 64 * 1024);
    assert_eq!(PROMPT_TRUNCATE_LENGTH, 200);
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
    assert_eq!(c_row.first_prompt.as_deref(), Some("first c"));
    assert_eq!(c_row.created_at, at(5));
    assert_eq!(c_row.updated_at, at(59));

    assert_eq!(b_row.session_id.as_str(), SESSION_B);
    assert_eq!(b_row.file_size, file_size(&b));
    assert_eq!(b_row.message_count, 3);
    assert_eq!(b_row.first_prompt.as_deref(), Some("first b"));
    assert_eq!(b_row.created_at, at(30));
    assert_eq!(b_row.updated_at, at(50));

    assert_eq!(a_row.session_id.as_str(), SESSION_A);
    assert_eq!(a_row.file_size, file_size(&a));
    assert_eq!(a_row.message_count, 2);
    assert_eq!(a_row.first_prompt.as_deref(), Some("first a"));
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
async fn first_prompt_prefers_first_prompt_entry_then_user_text_and_truncates() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let p = |id: &str| file_in(config_home.path(), "p", &format!("{id}.v2.jsonl"));

    // A：`first-prompt` 条目优先于任何 user 行，哪怕它排在 user 行之后。
    write_file(
        &p(SESSION_A),
        [
            user_line(1, "user first", None),
            assistant_line(2, None),
            first_prompt_line(json!("prompt from entry")),
            user_line(3, "from user", None),
        ]
        .concat(),
    );
    // B：没有 first-prompt → 首条非旁路 user 的字符串 content。
    write_file(
        &p(SESSION_B),
        [
            assistant_line(1, None),
            user_line(2, "from user text", None),
            user_line(3, "later", None),
        ]
        .concat(),
    );
    // C：没有 first-prompt → content 为数组时取首个 text 块。
    write_file(
        &p(SESSION_C),
        message_line(
            "user",
            1,
            None,
            json!({"content": [
                {"type": "text", "text": "block text"},
                {"type": "text", "text": "second block"},
            ]}),
        ),
    );
    // D：超过 200 字符 → 截到 200 字符 + "…"。
    let long = "x".repeat(PROMPT_TRUNCATE_LENGTH + 50);
    write_file(&p(SESSION_D), user_line(1, &long, None));
    // E：恰好 200 字符 → 原样，不加省略号。
    let exact = "y".repeat(PROMPT_TRUNCATE_LENGTH);
    write_file(&p(SESSION_E), user_line(1, &exact, None));

    let summaries = scan_summaries(&layout, None).await.unwrap();
    assert_eq!(
        by_id(&summaries, SESSION_A).first_prompt.as_deref(),
        Some("prompt from entry")
    );
    assert_eq!(
        by_id(&summaries, SESSION_B).first_prompt.as_deref(),
        Some("from user text")
    );
    assert_eq!(
        by_id(&summaries, SESSION_C).first_prompt.as_deref(),
        Some("block text")
    );
    assert_eq!(
        by_id(&summaries, SESSION_D).first_prompt,
        Some(format!("{}…", "x".repeat(PROMPT_TRUNCATE_LENGTH)))
    );
    assert_eq!(by_id(&summaries, SESSION_E).first_prompt, Some(exact));
}

#[tokio::test]
async fn first_prompt_skips_meta_users_and_content_without_text() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let p = |id: &str| file_in(config_home.path(), "p", &format!("{id}.v2.jsonl"));

    // A：旁路 user（isMeta=true）、content 为数字 / 对象 / 空串 / 首 text 块为空 / 数组里没有
    //    text 块的 user 都不算，assistant 行即使有文本也不算，直到一条真正的文本 user。
    write_file(
        &p(SESSION_A),
        [
            line(json!({"type": "user", "uuid": "u-1", "isMeta": true, "message": {"content": "meta"}})),
            line(json!({"type": "user", "uuid": "u-2", "isMeta": true, "message": {"content": [{"type": "text", "text": "meta block"}]}})),
            line(json!({"type": "user", "uuid": "u-3", "message": {"content": 42}})),
            line(json!({"type": "user", "uuid": "u-4", "message": {"content": {"role": "user", "content": "nested"}}})),
            line(json!({"type": "user", "uuid": "u-5", "message": {"content": ""}})),
            line(json!({"type": "user", "uuid": "u-6", "message": {"content": [{"type": "image"}, {"type": "text", "text": ""}]}})),
            line(json!({"type": "user", "uuid": "u-7", "message": {"content": [{"type": "tool_result", "tool_use_id": "t"}]}})),
            line(json!({"type": "user", "uuid": "u-8", "message": {"content": []}})),
            line(json!({"type": "assistant", "uuid": "a-1", "message": {"content": "assistant text"}})),
            line(json!({"type": "user", "uuid": "u-9", "message": {"content": [{"type": "text", "text": "real"}]}})),
        ]
        .concat(),
    );
    // B：只有旁路 user 与 assistant → 无。
    write_file(
        &p(SESSION_B),
        [
            line(json!({"type": "user", "uuid": "u-1", "isMeta": true, "message": {"content": "meta"}})),
            assistant_line(2, None),
        ]
        .concat(),
    );
    // C：first-prompt 条目的 firstPrompt 为空串 / 非字符串 → 视为无，退到 user 文本。
    write_file(
        &p(SESSION_C),
        [
            first_prompt_line(json!("")),
            first_prompt_line(json!(123)),
            user_line(1, "fallback", None),
        ]
        .concat(),
    );
    // D：isMeta 为 null / false / 缺失都算非旁路，只有 true 才跳过。
    write_file(
        &p(SESSION_D),
        [
            line(json!({"type": "user", "uuid": "u-1", "isMeta": null, "message": {"content": "null meta"}})),
            line(json!({"type": "user", "uuid": "u-2", "isMeta": false, "message": {"content": "false meta"}})),
        ]
        .concat(),
    );
    // E：只有非消息元数据 → 无。
    write_file(
        &p(SESSION_E),
        [
            line(json!({"type": "summary", "leafUuid": "s-1", "summary": "s"})),
            line(json!({"type": "custom-title", "sessionId": "s", "customTitle": "t"})),
        ]
        .concat(),
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    assert_eq!(
        by_id(&summaries, SESSION_A).first_prompt.as_deref(),
        Some("real")
    );
    assert_eq!(by_id(&summaries, SESSION_B).first_prompt, None);
    assert_eq!(
        by_id(&summaries, SESSION_C).first_prompt.as_deref(),
        Some("fallback")
    );
    assert_eq!(
        by_id(&summaries, SESSION_D).first_prompt.as_deref(),
        Some("null meta")
    );
    assert_eq!(by_id(&summaries, SESSION_E).first_prompt, None);
}

#[test]
fn truncate_prompt_cuts_on_char_boundaries_and_only_when_too_long() {
    // 恰好 200 字符：原样。
    let exact = "中".repeat(PROMPT_TRUNCATE_LENGTH);
    assert_eq!(truncate_prompt(&exact), exact);
    // 201 个 3 字节字符：截到 200 字符 + "…"（共 201 字符、601 字节），不会在字符中间断开。
    let truncated = truncate_prompt(&format!("{exact}中"));
    assert_eq!(truncated.chars().count(), PROMPT_TRUNCATE_LENGTH + 1);
    assert_eq!(truncated.len(), PROMPT_TRUNCATE_LENGTH * 3 + "…".len());
    assert_eq!(truncated.chars().last(), Some('…'));
    assert_eq!(truncated.trim_end_matches('…'), exact);
    // 4 字节 emoji 同理。
    let emoji = "🎉".repeat(PROMPT_TRUNCATE_LENGTH + 5);
    let truncated = truncate_prompt(&emoji);
    assert_eq!(truncated.chars().count(), PROMPT_TRUNCATE_LENGTH + 1);
    assert_eq!(
        truncated
            .chars()
            .take(PROMPT_TRUNCATE_LENGTH)
            .collect::<String>(),
        "🎉".repeat(PROMPT_TRUNCATE_LENGTH)
    );
    // 空串与短串原样。
    assert_eq!(truncate_prompt(""), "");
    assert_eq!(truncate_prompt("hi"), "hi");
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
    // 总大小远超 64KB 的 head 窗口：末尾那条带时间戳的行在窗口之外。
    assert!(bytes.len() as u64 > TAIL_WINDOW_BYTES);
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
    // created_at / updated_at 来自全文件遍历的首 / 末个可解析时间戳（末行 summary 没有时间戳，
    // 被跳过）；带末个时间戳的那一行在 head 窗口之外，窗口取不到。
    assert_eq!(summary.created_at, at(10));
    assert_eq!(summary.updated_at, at(59));
    assert_eq!(summary.first_prompt.as_deref(), Some("first"));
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
async fn first_prompt_comes_from_the_head_window_only() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let p = |id: &str| file_in(config_home.path(), "p", &format!("{id}.v2.jsonl"));
    let filler: Vec<u8> = (0..1500).flat_map(|n| assistant_line(n, None)).collect();
    assert!(filler.len() as u64 > TAIL_WINDOW_BYTES);

    // A：head 内只有 assistant，真正的首条 user 与 first-prompt 条目都在 64KB 之后 → 无。
    write_file(
        &p(SESSION_A),
        [
            filler.clone(),
            user_line(1, "beyond head", None),
            first_prompt_line(json!("beyond head too")),
        ]
        .concat(),
    );
    // B：head 内有 user；文件末尾的 first-prompt 条目在 head 之外，不被采用。
    write_file(
        &p(SESSION_B),
        [
            user_line(1, "head user", None),
            filler,
            first_prompt_line(json!("late entry")),
        ]
        .concat(),
    );

    let summaries = scan_summaries(&layout, None).await.unwrap();
    assert_eq!(by_id(&summaries, SESSION_A).first_prompt, None);
    assert_eq!(
        by_id(&summaries, SESSION_B).first_prompt.as_deref(),
        Some("head user")
    );
    // 计数仍是全文件精确值（1500 条 assistant + 1 条 user）。
    assert_eq!(by_id(&summaries, SESSION_A).message_count, 1501);
    assert_eq!(by_id(&summaries, SESSION_B).message_count, 1501);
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
    // 首行短（ts 10s）；末行是一条 > 64KB 的消息（ts 40s）。head 窗口里只有首行这一条完整行，
    // 文件末尾的 64KB 全在这一行内部、没有任何完整行：按窗口取末个时间戳会一无所获，
    // 时间戳必须来自读完了整行的全文件遍历。mtime 故意设成 2023 年，退到 mtime 会被发现。
    let giant = message_line(
        "assistant",
        2,
        Some(&iso(40)),
        json!({"content": [{"type": "text", "text": "x".repeat(200 * 1024)}]}),
    );
    let bytes = [user_line(1, "first", Some(&iso(10))), giant].concat();
    assert!(bytes.len() as u64 > TAIL_WINDOW_BYTES);
    let newlines_in_window = bytes[..TAIL_WINDOW_BYTES as usize]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count();
    assert_eq!(
        newlines_in_window, 1,
        "only the first line is complete inside the window"
    );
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
    assert_eq!(summary.first_prompt.as_deref(), Some("first"));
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

    let listed = scan_sub_summaries(&layout, None).await.unwrap();
    assert_eq!(
        sub_session_ids(&listed),
        [(SESSION_C, SESSION_D), (SESSION_A, SESSION_B)]
    );
    let child = &listed[1].summary;
    assert_eq!(child.message_count, 2);
    assert_eq!(child.first_prompt.as_deref(), Some("child task"));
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
    assert!(scan_sub_summaries(&layout, None).await.unwrap().is_empty());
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
        sub_session_ids(&scan_sub_summaries(&layout, None).await.unwrap()),
        [(SESSION_C, SESSION_D), (SESSION_A, SESSION_B)]
    );
    assert_eq!(
        sub_session_ids(&scan_sub_summaries(&layout, Some(1)).await.unwrap()),
        [(SESSION_C, SESSION_D)]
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
    assert!(scan_sub_summaries(&layout, None).await.unwrap().is_empty());

    let missing = tempfile::tempdir().unwrap();
    let missing_layout = Layout::new(missing.path().join("nowhere"));
    assert!(
        scan_sub_summaries(&missing_layout, None)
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
            "_codeagentRevision": 0,
            "format": 2,
            "cwd": "/w"
        })),
        encode_line(&json!({
            "type": "user",
            "uuid": "u-1",
            "timestamp": "2026-01-01T00:00:01.000Z",
            "_codeagentRevision": 1,
            "cwd": "D:\\work",
            "message": {"role": "user", "content": "first question"}
        })),
        encode_line(&json!({
            "type": "attachment",
            "subtype": "metadata-change/n",
            "isMute": true,
            "uuid": "m-1",
            "timestamp": "2026-01-01T00:00:02.000Z",
            "_codeagentRevision": 2,
            "plugin_name": "p",
            "name": "n",
            "value": "v"
        })),
        encode_line(&json!({
            "type": "user",
            "uuid": "u-2",
            "timestamp": "2026-01-01T00:00:03.000Z",
            "_codeagentRevision": 3,
            "cwd": "D:\\work",
            "message": {"role": "user", "content": "second question"}
        })),
        // 末尾没有换行但仍是完整 JSON 的一行：read_until 到 EOF 仍会返回它，计数语义与旧实现一致。
        b"{\"type\":\"user\",\"uuid\":\"tail\",\"_codeagentRevision\":4}".to_vec(),
    ];
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(&line);
    }
    fs::write(&path, bytes).unwrap();
    let session_id = SessionId::from(SESSION_A);
    let summary = scan_file(&path, &session_id).expect("summary should be produced");
    assert_eq!(summary.message_count, 3);
    assert_eq!(summary.first_prompt.as_deref(), Some("first question"));
    assert_eq!(summary.created_at, at(0));
    assert_eq!(summary.updated_at, at(3));
}
