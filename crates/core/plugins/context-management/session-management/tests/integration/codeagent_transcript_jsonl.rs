//! `transcript-jsonl` 后端的集成测试：只经公开 API（`JsonlStore` + `TranscriptStoreBackend` trait）验证。
//!
//! 全部用 `tempfile::tempdir()` 作 `config_home`，测试专用构造令入队立即写出，
//! 因此 `append_entry` 返回时条目已在盘上。工作目录用固定路径 `/w/rust`、`/w/a`、`/w/b`：
//! 它只被净化成项目目录名（`-w-rust` 等），不需要真实存在。
//!
//! 需要"只入队不写出"的用例用 `slow_store`（定时器一小时）。文件末尾的并发用例（删除赛跑、四线程
//! 冒烟）是普通 `#[test]`：本 crate 的 tokio 没有 `rt-multi-thread` 特性，它们自己起多个操作系统线程、
//! 各跑一个 current-thread 运行时，共享同一个 `Arc<JsonlStore>`。

use context_management_contracts::session::AttachmentMessageExt;
use context_management_contracts::session::MessageExt;
use context_management_contracts::transcript::{
    AssistantEntryInputExt, ConfirmedRead, SystemEntryInputExt, SystemMessageExt,
    TranscriptForkContent, TranscriptForkLocation, TranscriptForkRequest, UserEntryInputExt,
    UserMessageExt,
};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session::codec::message_entry;
use codeagent_plugin_session_management::codeagent::transcript::entry_value;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig,
};
use context_management_contracts::session::{AttachmentMessage, Message, MessageBlock, MessageId};
use context_management_contracts::transcript::JSONL_BACKEND_KIND;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, AssistantEntryInput, AssistantMessage, ChainEntryInput, EntryInput, EntryRecord,
    EntryType, EntryValue, KvFilter, MessagePart, MessageType, ReadDirection, ReadOptions,
    ReadParams, ReadRange, RevertAnchor, RevertBoundaryInput, SystemEntryInput, SystemMessage,
    TranscriptError, TranscriptMessageInput, TranscriptStoreBackend, TranscriptSummary,
    TranscriptTarget, UserEntryInput, UserMessage,
};
use core_contracts::SessionId;
use serde_json::{Value, json};

// ---- 辅助 ----

/// `2026-12-01T12:00:{second}.000Z` 的 epoch 毫秒。
/// 2026-12-01T00:00:00Z = 20 788 天 × 86 400 s = 1 796 083 200 s；再加 12 h = 1 796 126 400 s
/// （手工换算，不经被测代码）。
fn epoch_ms(second: u32) -> u64 {
    1_796_126_400_000 + u64::from(second) * 1_000
}

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// 默认被测存储：测试专用零延迟，不属于产品配置。
fn store(home: &Path) -> JsonlStore {
    JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home),
        Duration::ZERO,
        100 * 1024 * 1024,
    )
}

/// 慢定时器存储：条目只入队，一小时后才会被定时器写出——用于构造"已排队未写出"的状态。
fn slow_store(home: &Path) -> JsonlStore {
    JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home),
        Duration::from_secs(3600),
        100 * 1024 * 1024,
    )
}

/// 随机会话 ID（小写 v4）。
fn sid() -> SessionId {
    SessionId::from(uuid::Uuid::new_v4().to_string())
}

/// 测试用工作目录：只用来推导项目目录，不需要存在。
fn working_dir() -> &'static Path {
    Path::new("/w/rust")
}

/// 条目 `cwd` 字段的取值：config_home 路径字符串。
fn entry_cwd(home: &Path) -> String {
    home.to_string_lossy().into_owned()
}

/// 镜像布局契约（设计稿 3.1.6）：只保留 `[A-Za-z0-9_-]`，其余字节替换为 `-`。
fn sanitize(path: &Path) -> String {
    path.to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '-'
            }
        })
        .collect()
}

fn project_dir(home: &Path, working_directory: &Path) -> PathBuf {
    home.join("projects").join(sanitize(working_directory))
}

fn session_file(home: &Path, working_directory: &Path, session_id: &str) -> PathBuf {
    project_dir(home, working_directory).join(format!("{session_id}.v2.jsonl"))
}

fn session_dir(home: &Path, working_directory: &Path, session_id: &str) -> PathBuf {
    project_dir(home, working_directory).join(session_id)
}

fn agent_file(home: &Path, working_directory: &Path, session_id: &str, agent_id: &str) -> PathBuf {
    session_dir(home, working_directory, session_id)
        .join("subagents")
        .join(format!("agent-{agent_id}.v2.jsonl"))
}

/// 文件里的全部行，逐行解析为 JSON。
fn lines(path: &Path) -> Vec<Value> {
    let text = String::from_utf8(fs::read(path).unwrap()).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn uuids(records: &[EntryRecord]) -> Vec<&str> {
    records
        .iter()
        .map(|record| record.entry["uuid"].as_str().unwrap())
        .collect()
}

fn uuids_of_lines(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .map(|line| line["uuid"].as_str().unwrap())
        .collect()
}

fn revisions(records: &[EntryRecord]) -> Vec<u64> {
    records.iter().map(|record| record.revision).collect()
}

/// 文件第一条条目声明格式版本：把 `format` 并进这条条目（夹具专用，结构化插入）。
fn with_format(line: &str) -> String {
    let mut value: Value = serde_json::from_str(line).expect("fixture line is JSON");
    if let Some(fields) = value.as_object_mut() {
        fields.insert("format".to_owned(), json!(2));
    }
    value.to_string()
}

/// 文件里 `\n` 的个数 = 以换行结尾的行数。
fn newline_count(path: &Path) -> usize {
    fs::read(path)
        .unwrap()
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
}

/// 一条合法的磁盘 user 行（测试直接写盘用）。v2 不再写父链字段，`_parent` 仅为兼容旧调用点。
fn disk_line(uuid: &str, _parent: Option<&str>) -> String {
    json!({
        "type": "user",
        "uuid": uuid,
        "timestamp": "2026-12-01T12:00:00.000Z",
        "cwd": "/w",
        "message": { "content": uuid },
    })
    .to_string()
}

/// 直接在盘上放置「两条完整行 + 末尾半行」的会话文件，模拟崩溃留下的半行；返回文件路径。
fn write_session_with_partial_tail(home: &Path, session: &SessionId) -> PathBuf {
    let file = session_file(home, working_dir(), session.as_str());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        format!(
            "{}\n{}\n{{\"type\":\"use",
            with_format(&disk_line("u-1", None)),
            disk_line("u-2", Some("u-1"))
        ),
    )
    .unwrap();
    file
}

/// 文件恰为三条以换行结尾的行，uuid 依次为 `expected`。
#[track_caller]
fn assert_lines(path: &Path, expected: [&str; 3]) {
    let text = fs::read_to_string(path).unwrap();
    assert!(text.ends_with('\n'), "file must end with a newline");
    assert_eq!(
        newline_count(path),
        3,
        "exactly three newline-terminated entries"
    );
    assert_eq!(uuids_of_lines(&lines(path)), expected);
}

/// 递归收集 `root` 下的全部路径（排序后，便于比较）。
fn collect_paths(root: &Path) -> Vec<PathBuf> {
    fn visit(dir: &Path, found: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    visit(&path, found);
                }
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    visit(root, &mut found);
    found.sort();
    found
}

fn position(listed: &[TranscriptSummary], session: &SessionId) -> usize {
    listed
        .iter()
        .position(|summary| summary.session_id == *session)
        .unwrap_or_else(|| panic!("{session} not listed"))
}

async fn read(
    store: &JsonlStore,
    target: &TranscriptTarget,
    params: &ReadParams,
) -> Vec<EntryRecord> {
    store.read_events(target, params).await.unwrap()
}

async fn revisions_with(
    store: &JsonlStore,
    target: &TranscriptTarget,
    params: &ReadParams,
) -> Vec<u64> {
    revisions(&store.read_events(target, params).await.unwrap())
}

fn session_target(session_id: &SessionId) -> TranscriptTarget {
    TranscriptTarget::Session(session_id.clone())
}

fn agent_target(
    session_id: &SessionId,
    agent_id: &str,
    explicit_path: Option<PathBuf>,
) -> TranscriptTarget {
    TranscriptTarget::Agent {
        session_id: session_id.clone(),
        agent_id: agent_id.to_owned(),
        explicit_path,
    }
}

/// 断言 `result` 以 `BackendUnavailable { session_id }` 失败。
#[track_caller]
fn assert_unavailable<T: std::fmt::Debug>(
    result: Result<T, TranscriptError>,
    session_id: &SessionId,
) {
    assert!(
        matches!(
            &result,
            Err(TranscriptError::BackendUnavailable { session_id: actual }) if actual == session_id.as_str()
        ),
        "expected BackendUnavailable for {session_id}, got {result:?}"
    );
}

/// 断言 `result` 以 `IoError { session_id, .. }` 失败。
#[track_caller]
fn assert_io_error<T: std::fmt::Debug>(result: Result<T, TranscriptError>, session_id: &SessionId) {
    assert!(
        matches!(
            &result,
            Err(TranscriptError::IoError { session_id: actual, reason }) if actual == session_id.as_str() && !reason.is_empty()
        ),
        "expected IoError for {session_id}, got {result:?}"
    );
}

// ---- 条目构造 ----

/// 时间戳 `2026-12-01T12:00:{second}.000Z`：显式写入戳让活动叶子（时间戳最大者）的选取确定。
fn chain_input(cwd: &str, uuid: Option<&str>, second: u32) -> ChainEntryInput {
    ChainEntryInput {
        uuid: uuid.map(str::to_owned),
        timestamp: format!("2026-12-01T12:00:{second:02}.000Z"),
        is_sidechain: false,
        cwd: cwd.to_owned(),
        user_type: "external".into(),
        version: "1".into(),
    }
}

/// 一条带单个文本块的会话消息条目（HEAD 写入形态）；条目顶层的 `type` 由消息类型给出。
fn message_input(
    cwd: &str,
    kind: MessageType,
    uuid: Option<&str>,
    second: u32,
    text: &str,
) -> EntryInput {
    let chain = chain_input(cwd, uuid, second);
    let payload = UserMessage::from_blocks(
        MessageId::default(),
        &[MessageBlock::Text {
            text: text.to_owned(),
        }],
        false,
    );
    let message = match kind {
        MessageType::User => TranscriptMessageInput::User(UserEntryInput::new(
            chain,
            Default::default(),
            payload,
            false,
        )),
        MessageType::Assistant => TranscriptMessageInput::Assistant(AssistantEntryInput::new(
            chain,
            AssistantMessage {
                id: MessageId::default(),
                kind: "message".to_owned(),
                role: "assistant".to_owned(),
                content: vec![MessagePart::Text {
                    text: text.to_owned(),
                }],
                provider_id: None,
                model_id: None,
                metadata: None,
                usage: None,
                is_api_error: false,
                stop_reason: None,
                model_response_id: None,
                synthesized: false,
            },
        )),
        MessageType::System => TranscriptMessageInput::System(SystemEntryInput::new(
            chain,
            Default::default(),
            Some(SystemMessage::from_blocks(
                MessageId::default(),
                &[MessageBlock::Text {
                    text: text.to_owned(),
                }],
                false,
            )),
        )),
        MessageType::Attachment | MessageType::Extension => {
            unreachable!("测试条目只覆盖 user、assistant 与 system 消息")
        }
        MessageType::Operation => unreachable!("测试条目只覆盖 user、assistant 与 system 消息"),
    };
    EntryInput::TranscriptMessage(Box::new(message))
}

/// brief 指定的用户消息辅助（时间戳固定在 `:00`）。
fn user_input(cwd: &str, uuid: Option<&str>, text: &str) -> EntryInput {
    message_input(cwd, MessageType::User, uuid, 0, text)
}

fn assistant_input(cwd: &str, uuid: Option<&str>, second: u32, text: &str) -> EntryInput {
    message_input(cwd, MessageType::Assistant, uuid, second, text)
}

/// 子代理旁链消息：`isSidechain = true` 且带 `agentId`。
fn sidechain_input(
    cwd: &str,
    uuid: Option<&str>,
    second: u32,
    agent_id: &str,
    text: &str,
) -> EntryInput {
    let EntryInput::TranscriptMessage(mut message) =
        message_input(cwd, MessageType::User, uuid, second, text)
    else {
        unreachable!("message_input 恒返回 TranscriptMessage")
    };
    let TranscriptMessageInput::User(entry) = &mut *message else {
        unreachable!("user 消息恒返回 user 条目")
    };
    entry.chain.is_sidechain = true;
    entry.flags.agent_id = Some(agent_id.to_owned());
    EntryInput::TranscriptMessage(message)
}

/// `isSidechain = true` 但不带 `agentId` 的消息。
fn sidechain_without_agent_input(cwd: &str, uuid: Option<&str>, text: &str) -> EntryInput {
    let EntryInput::TranscriptMessage(mut message) =
        message_input(cwd, MessageType::User, uuid, 0, text)
    else {
        unreachable!("message_input 恒返回 TranscriptMessage")
    };
    let TranscriptMessageInput::User(entry) = &mut *message else {
        unreachable!("user 消息恒返回 user 条目")
    };
    entry.chain.is_sidechain = true;
    EntryInput::TranscriptMessage(message)
}

fn revert_input(
    cwd: &str,
    uuid: Option<&str>,
    second: u32,
    anchor: Option<RevertAnchor>,
) -> EntryInput {
    EntryInput::RevertBoundary(RevertBoundaryInput {
        chain: chain_input(cwd, uuid, second),
        anchor,
    })
}

fn compact_input(cwd: &str, uuid: Option<&str>, second: u32) -> EntryInput {
    EntryInput::CompactBoundary(chain_input(cwd, uuid, second))
}

/// 非链条目（元数据）的磁盘形态：无 `uuid`，不参与建链。
fn summary_value(leaf_uuid: &str, text: &str) -> EntryValue {
    json!({ "type": "summary", "leafUuid": leaf_uuid, "summary": text, "sessionId": "s" })
}

/// 与产品写入路径一致：条目输入经同一条编码得到落盘 JSON。
fn input_value(input: &EntryInput) -> EntryValue {
    entry_value(input.clone())
}

// ---- 配置 ----

#[test]
fn jsonl_store_config_deserializes_with_defaults_and_requires_config_home() {
    let minimal: JsonlStoreConfig =
        serde_json::from_value(json!({ "config_home": "/home/x" })).unwrap();
    assert_eq!(minimal.config_home, Path::new("/home/x"));
    assert!(minimal.persistence_enabled);

    let explicit: JsonlStoreConfig = serde_json::from_value(json!({
        "config_home": "/home/y",
        "flush_interval": 250,
        "max_chunk_bytes": 4096,
        "persistence_enabled": false,
    }))
    .unwrap();
    assert_eq!(explicit.config_home, Path::new("/home/y"));
    assert!(!explicit.persistence_enabled);

    // 旧字段只在读取时容忍，不能作为产品配置再次写出。
    let encoded = serde_json::to_value(&explicit).unwrap();
    assert!(encoded.get("flush_interval").is_none());
    assert!(encoded.get("max_chunk_bytes").is_none());
    assert_eq!(encoded["config_home"], "/home/y");

    // config_home 必填：缺失即反序列化失败。
    assert!(serde_json::from_value::<JsonlStoreConfig>(json!({ "flush_interval": 1 })).is_err());

    let defaults = JsonlStoreConfig::new("/home/z");
    assert_eq!(defaults.config_home, Path::new("/home/z"));
    assert!(defaults.persistence_enabled);
}

/// R35：配置指纹是配置的 JSON 序列化，恒为 `Some`——同配置的两个实例指纹相等，任一字段不同即不等。
#[test]
fn jsonl_store_config_fingerprint_is_the_serialized_config() {
    let a = JsonlStore::new(JsonlStoreConfig::new("/home/x"));
    let fingerprint = a
        .config_fingerprint()
        .expect("the jsonl backend always provides a fingerprint");
    assert_eq!(
        fingerprint,
        serde_json::to_string(&JsonlStoreConfig::new("/home/x")).unwrap()
    );
    assert_eq!(
        JsonlStore::new(JsonlStoreConfig::new("/home/x")).config_fingerprint(),
        Some(fingerprint.clone())
    );
    assert_ne!(
        JsonlStore::new(JsonlStoreConfig::new("/home/y")).config_fingerprint(),
        Some(fingerprint.clone()),
        "another config_home is another config"
    );
    let mut toggled = JsonlStoreConfig::new("/home/x");
    toggled.persistence_enabled = false;
    assert_ne!(
        JsonlStore::new(toggled).config_fingerprint(),
        Some(fingerprint),
        "any other field difference is another config"
    );
}

/// 旧配置的写队列参数仅供兼容读取，不再改变生产行为或注册指纹。
#[test]
fn legacy_write_settings_are_ignored_by_config_and_fingerprint() {
    let old: JsonlStoreConfig = serde_json::from_value(json!({
        "config_home": "/home/x",
        "flush_interval": 1,
        "max_chunk_bytes": 8,
        "persistence_enabled": true
    }))
    .unwrap();
    let current = JsonlStoreConfig::new("/home/x");
    assert_eq!(
        serde_json::to_value(&old).unwrap(),
        serde_json::to_value(&current).unwrap()
    );
    assert!(
        serde_json::to_value(&old)
            .unwrap()
            .get("flush_interval")
            .is_none()
    );
    assert!(
        serde_json::to_value(&old)
            .unwrap()
            .get("max_chunk_bytes")
            .is_none()
    );
    assert_eq!(
        JsonlStore::new(old).config_fingerprint(),
        JsonlStore::new(current).config_fingerprint()
    );
}

// ---- 创建与追加 ----

#[tokio::test]
async fn create_then_append_writes_flat_camel_case_line_and_returns_receipt() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();

    assert_eq!(store.kind(), JSONL_BACKEND_KIND);
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "",
        "create 只建空文件，不写条目"
    );

    let receipt = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "hi")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.entry_seq, 0);
    assert_eq!(receipt.revision, 0);
    assert_eq!(receipt.receipt_id, format!("{}:0", session.as_str()));
    assert_eq!(receipt.uuid, "u-1");

    let bytes = fs::read(&file).unwrap();
    assert!(bytes.ends_with(b"\n"), "行以换行结尾");
    assert_eq!(
        bytes.iter().filter(|&&byte| byte == b'\n').count(),
        1,
        "恰好一条内容行"
    );
    let line = lines(&file).pop().unwrap();
    assert_eq!(line["type"], "user");
    assert_eq!(line["uuid"], "u-1");
    assert_eq!(line["message"]["role"], "user", "{line}");
    assert_eq!(line["message"]["content"], "hi", "{line}");
    assert!(
        line.get("parentUuid").is_none(),
        "首条 parentUuid=null 由 normalize_entry 剥离"
    );
    assert_eq!(line["cwd"], cwd.as_str());
    assert_eq!(line["isSidechain"], false);
    assert_eq!(line["userType"], "external");
    assert_eq!(line["version"], "1");
    assert_eq!(line["timestamp"], "2026-12-01T12:00:00.000Z");
    assert!(line.get("chain").is_none(), "chain 必须扁平");
    for key in [
        "isMeta",
        "agentId",
        "toolUseResult",
        "sourceToolAssistantUuid",
        "entrypoint",
        "logicalParentUuid",
    ] {
        assert!(line.get(key).is_none(), "顶层 null 键 {key} 不落盘");
    }
}

#[tokio::test]
async fn appended_lines_lead_with_type_subtype_uuid_and_timestamp() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    for input in [
        user_input(&cwd, Some("u-1"), "q1"),
        compact_input(&cwd, Some("cb"), 1),
        user_input(&cwd, Some("u-2"), "q2"),
    ] {
        store
            .append_entry(&session, input_value(&input), None, None)
            .await
            .unwrap();
    }

    let text =
        fs::read_to_string(session_file(home.path(), working_dir(), session.as_str())).unwrap();
    let mut raw = text.lines();
    // 第一条条目声明格式版本，键序仍是 type → uuid → timestamp → 内部修订号。
    let first = raw.next().unwrap();
    assert!(
        first.starts_with(concat!(
            r#"{"type":"user","uuid":"u-1","timestamp":"2026-12-01T12:00:00.000Z","#,
            r#""_codeagentRevision":0,"#
        )) && first.contains(r#""format":2"#),
        "{text}"
    );
    // 带 subtype 的条目：subtype 紧跟 type。
    assert!(
        raw.next().unwrap().starts_with(concat!(
            r#"{"type":"system","subtype":"compact_boundary","uuid":"cb","#,
            r#""timestamp":"2026-12-01T12:00:01.000Z","_codeagentRevision":1,"#
        )),
        "{text}"
    );
    assert!(
        raw.next().unwrap().starts_with(concat!(
            r#"{"type":"user","uuid":"u-2","timestamp":"2026-12-01T12:00:00.000Z","#,
            r#""_codeagentRevision":2,"#
        )),
        "{text}"
    );
    // 读回：内容条目按文件序，元数据（压缩边界）接在消息之后。
    let records = read(&store, &session_target(&session), &ReadParams::default()).await;
    assert_eq!(uuids(&records), ["u-1", "u-2", "cb"]);
}

#[tokio::test]
async fn attachment_entries_land_as_type_attachment_with_a_top_level_payload() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let content = json!("2026-12-08");
    let mut attachment =
        Message::Attachment(AttachmentMessage::new("date_change", content.clone()));
    {
        let head = attachment.head_mut();
        head.id = MessageId("msg-attachment".into());
        head.uuid = "att-1".into();
        head.timestamp = "2026-12-01T12:00:00.000Z".into();
    }
    let input =
        EntryInput::TranscriptMessage(Box::new(message_entry(&attachment, Path::new(&cwd))));
    store
        .append_entry(&session, input_value(&input), None, None)
        .await
        .unwrap();

    let lines = lines(&session_file(home.path(), working_dir(), session.as_str()));
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    // 附件条目：type=attachment，提供方类型与载荷都收在内层 `message` 里。
    assert_eq!(line["type"], "attachment");
    assert_eq!(line["uuid"], "att-1");
    assert_eq!(line["message"]["type"], "date_change");
    assert_eq!(line["message"]["content"], content);
    assert_eq!(line["message"]["messageId"], "msg-attachment");
    assert!(
        line.get("subtype").is_none(),
        "no top-level subtype: {line}"
    );
    assert!(
        line.get("content").is_none(),
        "no top-level content: {line}"
    );

    // 读回：附件条目属于消息类，按修订序返回。
    let records = read(&store, &session_target(&session), &ReadParams::default()).await;
    assert_eq!(uuids(&records), ["att-1"]);
    assert_eq!(records[0].entry["message"]["type"], "date_change");
    assert_eq!(records[0].entry["message"]["content"], content);
}

#[tokio::test]
async fn append_assigns_sequential_revisions_and_generates_uuids() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    let first = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "one")),
            None,
            None,
        )
        .await
        .unwrap();
    let second = store
        .append_entry(
            &session,
            input_value(&assistant_input(&cwd, Some("u-2"), 1, "two")),
            None,
            None,
        )
        .await
        .unwrap();
    let third = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, None, "three")),
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!((first.revision, second.revision, third.revision), (0, 1, 2));
    assert_eq!(
        (first.entry_seq, second.entry_seq, third.entry_seq),
        (0, 1, 2)
    );
    assert_eq!(second.receipt_id, format!("{}:1", session.as_str()));
    assert!(!third.uuid.is_empty(), "缺省 uuid 由后端生成并经回执返回");
    assert_ne!(third.uuid, "u-1");
    assert_ne!(third.uuid, "u-2");

    let on_disk = lines(&session_file(home.path(), working_dir(), session.as_str()));
    assert_eq!(on_disk.len(), 3);
    // v2 不写父链字段：条目顺序即文件顺序。
    for line in &on_disk {
        assert!(line.get("parentUuid").is_none());
        assert!(line.get("logicalParentUuid").is_none());
    }
    assert_eq!(on_disk[2]["uuid"], third.uuid);
    // 时间戳缺省由后端补。
    assert!(
        on_disk[2]["timestamp"]
            .as_str()
            .is_some_and(|stamp| stamp.ends_with('Z'))
    );
}

#[tokio::test]
async fn append_rejects_stale_expected_revision() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "one")),
            None,
            None,
        )
        .await
        .unwrap();
    let stale = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-2"), "two")),
            Some(0),
            None,
        )
        .await;
    assert!(matches!(
        stale,
        Err(TranscriptError::StaleRevision {
            expected: 0,
            actual: 1
        })
    ));
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert_eq!(lines(&file).len(), 1, "被拒条目不落盘");

    let ok = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-2"), "two")),
            Some(1),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ok.revision, 1);
    assert_eq!(lines(&file).len(), 2);
}

#[tokio::test]
async fn append_is_idempotent_per_operation_id_within_process() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    let other = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .create_transcripts(&other, working_dir(), None)
        .await
        .unwrap();

    let first = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, None, "a")),
            None,
            Some("op-1".into()),
        )
        .await
        .unwrap();
    let again = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, None, "b")),
            None,
            Some("op-1".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        (
            again.entry_seq,
            again.revision,
            again.receipt_id.as_str(),
            again.uuid.as_str()
        ),
        (
            first.entry_seq,
            first.revision,
            first.receipt_id.as_str(),
            first.uuid.as_str()
        ),
        "重复提交返回原回执"
    );
    let file = session_file(home.path(), working_dir(), session.as_str());
    let on_disk = lines(&file);
    assert_eq!(on_disk.len(), 1, "重复提交不写入");
    assert_eq!(on_disk[0]["uuid"], first.uuid);

    let second = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, None, "c")),
            None,
            Some("op-2".into()),
        )
        .await
        .unwrap();
    assert_eq!(second.revision, 1);
    assert_eq!(lines(&file).len(), 2);

    // 幂等键按会话隔离：另一会话的同名 operation_id 照常写入。
    let other_receipt = store
        .append_entry(
            &other,
            input_value(&user_input(&cwd, None, "d")),
            None,
            Some("op-1".into()),
        )
        .await
        .unwrap();
    assert_eq!(other_receipt.revision, 0);
    assert_ne!(other_receipt.receipt_id, first.receipt_id);
    assert_eq!(
        lines(&session_file(home.path(), working_dir(), other.as_str())).len(),
        1
    );
}

#[tokio::test]
async fn cold_store_replays_main_transcript_operation_from_complete_line() {
    let original = tempdir();
    let reopened = tempdir();
    let session = sid();
    let entry = input_value(&user_input(&entry_cwd(original.path()), None, "one"));
    let first = store(original.path());
    first
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let committed = first
        .append_entry(&session, entry.clone(), Some(0), Some("accepted".into()))
        .await
        .unwrap();
    drop(first);

    // A different config home keeps the in-process receipt table cold.
    let source = session_file(original.path(), working_dir(), session.as_str());
    let restored = session_file(reopened.path(), working_dir(), session.as_str());
    fs::create_dir_all(restored.parent().unwrap()).unwrap();
    fs::copy(source, &restored).unwrap();
    OpenOptions::new()
        .append(true)
        .open(&restored)
        .unwrap()
        .write_all(br#"{"type":"user","uuid":"partial","_codeagentOperationId":"retry"}"#)
        .unwrap();

    let second = store(reopened.path());
    let replayed = second
        .append_entry(&session, entry.clone(), Some(0), Some("accepted".into()))
        .await
        .unwrap();
    assert_eq!(replayed.revision, committed.revision);
    assert_eq!(replayed.uuid, committed.uuid);
    assert_eq!(replayed.receipt_id, committed.receipt_id);
    assert_eq!(lines(&restored).len(), 1);

    let new = second
        .append_entry(&session, entry, Some(1), Some("retry".into()))
        .await
        .unwrap();
    assert_eq!(new.revision, 1);
    assert_ne!(new.uuid, "partial");
    let records = read(&second, &session_target(&session), &ReadParams::default()).await;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].operation_id.as_deref(), Some("accepted"));
    assert_eq!(records[1].operation_id.as_deref(), Some("retry"));
    assert!(
        records
            .iter()
            .all(|record| record.entry.get("_codeagentOperationId").is_none())
    );
}

#[tokio::test]
async fn concurrent_retries_with_one_operation_id_share_a_single_write() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    let first = store.append_entry(
        &session,
        input_value(&user_input(&cwd, None, "first")),
        None,
        Some("op-concurrent".into()),
    );
    let second = store.append_entry(
        &session,
        input_value(&user_input(&cwd, None, "second")),
        None,
        Some("op-concurrent".into()),
    );
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first.receipt_id, second.receipt_id);
    assert_eq!(first.uuid, second.uuid);
    assert_eq!(
        lines(&session_file(home.path(), working_dir(), session.as_str())).len(),
        1,
        "同 ID 并发重试只能落盘一条"
    );
}

#[tokio::test]
async fn concurrent_duplicate_uuid_retries_share_a_single_write() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    let first = store.append_entry(
        &session,
        input_value(&user_input(&cwd, Some("u-concurrent"), "first")),
        None,
        None,
    );
    let second = store.append_entry(
        &session,
        input_value(&user_input(&cwd, Some("u-concurrent"), "second")),
        None,
        None,
    );
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first.receipt_id, second.receipt_id);
    assert_eq!(first.uuid, second.uuid);
    assert_eq!(first.uuid, "u-concurrent");
    assert_eq!(
        lines(&session_file(home.path(), working_dir(), session.as_str())).len(),
        1,
        "同 UUID 并发重试只能落盘一条"
    );
}

#[tokio::test]
async fn duplicate_uuid_skips_write_and_returns_original_receipt() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    let first = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "a")),
            None,
            None,
        )
        .await
        .unwrap();
    let duplicate = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "b")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(duplicate.entry_seq, first.entry_seq);
    assert_eq!(duplicate.revision, 0);
    assert_eq!(duplicate.receipt_id, format!("{}:0", session.as_str()));
    assert_eq!(duplicate.uuid, "u-1");

    let file = session_file(home.path(), working_dir(), session.as_str());
    let on_disk = lines(&file);
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0]["message"]["content"], json!("a"));
    let records = read(&store, &session_target(&session), &ReadParams::default()).await;
    assert_eq!(uuids(&records), ["u-1"]);

    // 重复不占号：下一条新条目紧接原修订。
    let next = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-2"), "c")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(next.revision, 1);
}

#[tokio::test]
async fn append_after_delete_is_fenced_and_does_not_recreate_file() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "a")),
            None,
            None,
        )
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());

    let report = store.delete_transcript(&session, true).await.unwrap();
    assert_eq!(report.file_removed, Some(true));
    assert!(!file.exists());

    let fenced = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-2"), "b")),
            None,
            None,
        )
        .await;
    assert!(matches!(
        fenced,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));
    let fenced = store
        .create_transcripts(&session, working_dir(), None)
        .await;
    assert!(matches!(
        fenced,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));
    assert!(!file.exists(), "栅栏后的写入不得重建文件");
}

#[tokio::test]
async fn non_object_entry_is_rejected_with_backend_error() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    for entry in [Value::Null, json!([]), json!("text")] {
        let rejected = store.append_entry(&session, entry, None, None).await;
        assert!(
            matches!(
                &rejected,
                Err(TranscriptError::BackendError { session_id, reason })
                    if session_id == session.as_str() && !reason.is_empty()
            ),
            "got {rejected:?}"
        );
    }
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert_eq!(fs::read_to_string(&file).unwrap(), "", "被拒条目不留内容");

    // 被拒条目不占号。
    let next = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "ok")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(next.revision, 0);
}

#[tokio::test]
async fn create_transcripts_is_idempotent_and_preserves_the_revision_counter() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "a")),
            None,
            None,
        )
        .await
        .unwrap();

    // 再次创建：复用同一文件，不截断、不重置修订计数。
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let second = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-2"), "b")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(second.revision, 1);
    let on_disk = lines(&session_file(home.path(), working_dir(), session.as_str()));
    assert_eq!(uuids_of_lines(&on_disk), ["u-1", "u-2"]);
    assert!(on_disk[1].get("parentUuid").is_none(), "v2 不再写父链字段");
}

/// R36 / AR-J1-09b：`create_transcripts` 复用既有转录，哪怕它落在**另一个项目目录**里。同一个 cwd 的
/// 另一种拼写（Windows 短路径、worktree 路径）会净化成不同的项目目录；不复用的话会得到一份空转录、
/// 历史被劈成两份。
#[tokio::test]
async fn create_transcripts_reuses_a_transcript_found_under_another_project_dir() {
    let home = tempdir();
    let session = sid();
    let long = Path::new("/proj/long-path");
    let short = Path::new("/proj/long-pa~1");
    assert_ne!(
        sanitize(long),
        sanitize(short),
        "前提：两种拼写净化成不同的项目目录"
    );

    // store A：以长路径创建并写入 3 条。
    let store_a = store(home.path());
    store_a
        .create_transcripts(&session, long, None)
        .await
        .unwrap();
    let cwd = entry_cwd(home.path());
    for uuid in ["u-1", "u-2", "u-3"] {
        store_a
            .append_entry(
                &session,
                input_value(&user_input(&cwd, Some(uuid), uuid)),
                None,
                None,
            )
            .await
            .unwrap();
    }
    store_a.flush(&session).await.unwrap();
    let original = session_file(home.path(), long, session.as_str());
    assert_eq!(lines(&original).len(), 3);

    // store B（全新实例，同一 config_home）：以短路径调用 create_transcripts。
    let store_b = store(home.path());
    store_b
        .create_transcripts(&session, short, None)
        .await
        .unwrap();
    let forked = session_file(home.path(), short, session.as_str());
    assert!(
        !forked.exists(),
        "不得在另一种拼写的项目目录下再建一份空转录"
    );
    assert!(
        !project_dir(home.path(), short).exists(),
        "连那个项目目录都不该出现"
    );

    // 读到的是同一份 3 条；追加续接原文件的修订，并写回原文件。
    assert_eq!(
        uuids(&read(&store_b, &session_target(&session), &ReadParams::default()).await),
        ["u-1", "u-2", "u-3"]
    );
    let receipt = store_b
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-4"), "four")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.revision, 3, "修订从既有转录续接");
    assert_eq!(
        uuids_of_lines(&lines(&original)),
        ["u-1", "u-2", "u-3", "u-4"]
    );
    // 整个 projects 下只有一份 {sid}.v2.jsonl，列表里也只有这一个会话。
    let copies = collect_paths(&home.path().join("projects"))
        .into_iter()
        .filter(|path| path.ends_with(format!("{session}.v2.jsonl")))
        .count();
    assert_eq!(copies, 1, "no second copy of the transcript");
    assert_eq!(store_b.list_transcripts(None).await.unwrap().len(), 1);

    // 会话目录同样沿用原项目目录：子代理文件落在原处，短路径的项目目录始终不存在。
    store_b
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side")),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(agent_file(home.path(), long, session.as_str(), "a1").is_file());
    assert!(!session_dir(home.path(), short, session.as_str()).exists());
}

// ---- 读取 ----

#[tokio::test]
async fn read_events_returns_reachable_view_and_skips_reverted() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let inputs = [
        (
            message_input(&cwd, MessageType::User, Some("u-1"), 0, "q1"),
            0,
        ),
        (assistant_input(&cwd, Some("u-2"), 1, "a1"), 1),
        (
            // 旧格式的回退边界：v2 不再产出它，但旧文件里带着 `parentUuid` 锚点，读取要认。
            revert_input(&cwd, Some("u-3"), 2, Some(RevertAnchor::Uuid("u-1".into()))),
            2,
        ),
        (
            message_input(&cwd, MessageType::User, Some("u-4"), 3, "q2"),
            3,
        ),
    ];
    for (input, expected) in inputs {
        let confirmed = (expected == 1).then(|| "confirmed-assistant".to_owned());
        let receipt = store
            .append_entry(&session, input_value(&input), None, confirmed)
            .await
            .unwrap();
        assert_eq!(receipt.revision, expected);
    }
    let on_disk = lines(&session_file(home.path(), working_dir(), session.as_str()));
    assert_eq!(on_disk[2]["type"], "system");
    assert_eq!(on_disk[2]["subtype"], "revert_boundary");

    let target = session_target(&session);
    let reachable = read(&store, &target, &ReadParams::default()).await;
    // v2 不写锚点：没有锚点的回退边界等价于清空前缀，边界条目自己留在视图里。
    assert_eq!(uuids(&reachable), ["u-3", "u-4"]);
    assert_eq!(revisions(&reachable), [2, 3]);
    assert_eq!(reachable[0].created_at, epoch_ms(2));
    assert_eq!(reachable[1].created_at, epoch_ms(3));
    assert!(reachable.iter().all(|record| record.operation_id.is_none()));

    let mut confirmed = ReadParams::default();
    confirmed.opts.confirmed = Some(context_management_contracts::transcript::ConfirmedRead {
        revision: 1,
        operation_id: "confirmed-assistant".to_owned(),
    });
    let snapshot = read(&store, &target, &confirmed).await;
    assert_eq!(uuids(&snapshot), ["u-1", "u-2"]);
    confirmed.opts.confirmed.as_mut().unwrap().operation_id = "other-append".to_owned();
    assert!(matches!(
        store.read_events(&target, &confirmed).await,
        Err(TranscriptError::BackendUnavailable { .. })
    ));

    let all = read(
        &store,
        &target,
        &ReadParams {
            opts: ReadOptions {
                keep_dead_branches: true,
                ..ReadOptions::default()
            },
            ..ReadParams::default()
        },
    )
    .await;
    assert_eq!(uuids(&all), ["u-1", "u-2", "u-3", "u-4"]);

    // A tolerant read ignores a damaged line. A confirmed prefix must fail
    // because it can no longer prove that the earlier message was present.
    let path = session_file(home.path(), working_dir(), session.as_str());
    let raw = std::fs::read_to_string(&path).unwrap();
    let mut rewritten: Vec<_> = raw.lines().collect();
    rewritten[1] = "{damaged";
    std::fs::write(&path, rewritten.join("\n") + "\n").unwrap();
    confirmed.opts.confirmed.as_mut().unwrap().operation_id = "confirmed-assistant".to_owned();
    assert!(matches!(
        store.read_events(&target, &confirmed).await,
        Err(TranscriptError::BackendUnavailable { .. })
    ));
}

#[tokio::test]
async fn confirmed_branch_freezes_each_ancestor_at_its_fork_cut() {
    let home = tempdir();
    let live = store(home.path());
    let cwd = entry_cwd(home.path());
    let root = sid();
    let child = sid();
    let leaf = sid();
    live.create_transcripts(&root, working_dir(), None)
        .await
        .unwrap();

    let mut revision = 0;
    for (session, uuid, next_branch) in [
        (&root, "root-input", Some(&child)),
        (&child, "child-input", Some(&leaf)),
        (&leaf, "leaf-input", None),
    ] {
        let input = message_input(&cwd, MessageType::User, Some(uuid), 0, uuid);
        let receipt = live
            .append_entry(
                session,
                input_value(&input),
                Some(revision),
                Some(uuid.to_owned()),
            )
            .await
            .unwrap();
        assert_eq!(receipt.revision, revision);
        revision += 1;
        if let Some(target) = next_branch {
            live.fork_transcript(TranscriptForkRequest {
                source_session_id: session.clone(),
                target_session_id: target.clone(),
                location: TranscriptForkLocation::SessionFile,
                content: TranscriptForkContent::Branch { cut: revision },
            })
            .await
            .unwrap();
        }
    }

    for (session, uuid) in [
        (&root, "late-root"),
        (&child, "late-child"),
        (&leaf, "late-leaf"),
    ] {
        let input = message_input(&cwd, MessageType::User, Some(uuid), 0, uuid);
        live.append_entry(session, input_value(&input), None, None)
            .await
            .unwrap();
    }

    let target = session_target(&leaf);
    let params = ReadParams {
        opts: ReadOptions {
            confirmed: Some(ConfirmedRead {
                revision: 2,
                operation_id: "leaf-input".to_owned(),
            }),
            ..ReadOptions::default()
        },
        ..ReadParams::default()
    };
    let reopened = store(home.path());
    let ordinary = read(&reopened, &target, &ReadParams::default()).await;
    assert_eq!(
        uuids(&ordinary),
        ["root-input", "child-input", "leaf-input", "late-leaf"]
    );
    assert_eq!(revisions(&ordinary), [0, 1, 2, 3]);
    let exact = read(&reopened, &target, &params).await;
    assert_eq!(uuids(&exact), ["root-input", "child-input", "leaf-input"]);

    let source = session_file(home.path(), working_dir(), root.as_str());
    let original = fs::read_to_string(&source).unwrap();
    let mut source_lines: Vec<_> = original.lines().collect();
    source_lines[1] = "damaged outside the cut";
    fs::write(&source, source_lines.join("\n") + "\n").unwrap();
    let reopened = store(home.path());
    assert_eq!(
        uuids(&read(&reopened, &target, &params).await),
        ["root-input", "child-input", "leaf-input"]
    );
    source_lines[0] = "damaged inside the cut";
    fs::write(&source, source_lines.join("\n") + "\n").unwrap();
    assert!(matches!(
        reopened.read_events(&target, &params).await,
        Err(TranscriptError::BackendUnavailable { .. })
    ));
}
/// 旧文件里的回退边界带 `parentUuid` 锚点：读取时按锚点回退并保留锚点消息。
#[tokio::test]
async fn legacy_revert_boundary_with_parent_uuid_rewinds() {
    let home = tempdir();
    let store = store(home.path());
    let session = sid();
    let file = session_file(home.path(), working_dir(), session.as_str());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let boundary = json!({
        "type": "system",
        "subtype": "revert_boundary",
        "uuid": "u-3",
        "timestamp": "2026-12-01T12:00:02.000Z",
        "parentUuid": "u-1",
    });
    fs::write(
        &file,
        format!(
            "{}\n{}\n{boundary}\n{}\n",
            with_format(&disk_line("u-1", None)),
            disk_line("u-2", Some("u-1")),
            disk_line("u-4", Some("u-3")),
        ),
    )
    .unwrap();
    assert_eq!(
        uuids(&read(&store, &session_target(&session), &ReadParams::default()).await),
        ["u-1", "u-3", "u-4"]
    );
}

#[tokio::test]
async fn read_events_post_compact_only_truncates_even_with_dead_branches_kept() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    for input in [
        user_input(&cwd, Some("u-1"), "q1"),
        compact_input(&cwd, Some("cb"), 1),
        message_input(&cwd, MessageType::User, Some("u-2"), 2, "q2"),
    ] {
        store
            .append_entry(&session, input_value(&input), None, None)
            .await
            .unwrap();
    }
    let on_disk = lines(&session_file(home.path(), working_dir(), session.as_str()));
    assert_eq!(on_disk[1]["subtype"], "compact_boundary");

    let target = session_target(&session);
    // 默认：压缩边界之前的消息不进视图（v2 没有父链可回溯）。
    let default = read(&store, &target, &ReadParams::default()).await;
    assert_eq!(uuids(&default), ["u-1", "u-2", "cb"]);
    let keep_dead = read(
        &store,
        &target,
        &ReadParams {
            opts: ReadOptions {
                keep_dead_branches: true,
                ..ReadOptions::default()
            },
            ..ReadParams::default()
        },
    )
    .await;
    assert_eq!(uuids(&keep_dead), ["u-1", "cb", "u-2"]);
    // 全量下标仍受 post_compact_only 截断。
    let post_compact = read(
        &store,
        &target,
        &ReadParams {
            opts: ReadOptions {
                keep_dead_branches: true,
                post_compact_only: true,
                ..ReadOptions::default()
            },
            ..ReadParams::default()
        },
    )
    .await;
    assert_eq!(uuids(&post_compact), ["cb", "u-2"]);
}

#[tokio::test]
async fn read_events_filters_by_select_range_limit_and_direction() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    // 修订 0..4：u1(user) summary u2(user) u3(assistant) u4(user)。
    let entries = [
        (input_value(&user_input(&cwd, Some("u-1"), "one")), 0),
        (summary_value("u-1", "s"), 1),
        (input_value(&user_input(&cwd, Some("u-2"), "two")), 2),
        (
            input_value(&assistant_input(&cwd, Some("u-3"), 1, "three")),
            3,
        ),
        (input_value(&user_input(&cwd, Some("u-4"), "four")), 4),
    ];
    for (entry, expected) in entries {
        let receipt = store
            .append_entry(&session, entry, None, None)
            .await
            .unwrap();
        assert_eq!(receipt.revision, expected);
    }
    let target = session_target(&session);
    /// 期望的修订序列（字面量按 `u64` 推断，空列表也可用）。
    fn expected(revisions: &[u64]) -> &[u64] {
        revisions
    }
    macro_rules! assert_revisions {
        ($params:expr, [$($expected:literal),* $(,)?] $(,)?) => {
            assert_eq!(
                revisions_with(&store, &target, &$params).await.as_slice(),
                expected(&[$($expected),*])
            );
        };
    }

    assert_revisions!(ReadParams::default(), [0, 2, 3, 4, 1]);
    assert_revisions!(
        ReadParams {
            select: Some(vec![EntryType::TranscriptMessage]),
            ..ReadParams::default()
        },
        [0, 2, 3, 4],
    );
    assert_revisions!(
        ReadParams {
            select: Some(vec![EntryType::Summary]),
            ..ReadParams::default()
        },
        [1],
    );
    assert_revisions!(
        ReadParams {
            select: Some(vec![EntryType::Tag]),
            ..ReadParams::default()
        },
        [],
    );
    assert_revisions!(
        ReadParams {
            key_values: Some(KvFilter {
                key_values: vec![("type".into(), json!("user"))],
            }),
            ..ReadParams::default()
        },
        [0, 2, 4],
    );
    // 多键联合匹配：全部键值相等才算命中。
    assert_revisions!(
        ReadParams {
            key_values: Some(KvFilter {
                key_values: vec![
                    ("type".into(), json!("user")),
                    ("uuid".into(), json!("u-4"))
                ],
            }),
            ..ReadParams::default()
        },
        [4],
    );
    assert_revisions!(
        ReadParams {
            key_values: Some(KvFilter {
                key_values: vec![
                    ("type".into(), json!("user")),
                    ("uuid".into(), json!("nope"))
                ],
            }),
            ..ReadParams::default()
        },
        [],
    );
    assert_revisions!(
        ReadParams {
            range: ReadRange {
                from: 1,
                to: Some(3),
                limit: None,
            },
            ..ReadParams::default()
        },
        [2, 3, 1],
    );
    assert_revisions!(
        ReadParams {
            range: ReadRange {
                from: 2,
                to: None,
                limit: None,
            },
            ..ReadParams::default()
        },
        [2, 3, 4],
    );
    // 区间无效：空。
    assert_revisions!(
        ReadParams {
            range: ReadRange {
                from: 2,
                to: Some(1),
                limit: None,
            },
            ..ReadParams::default()
        },
        [],
    );
    assert_revisions!(
        ReadParams {
            range: ReadRange {
                from: 10,
                to: None,
                limit: None,
            },
            ..ReadParams::default()
        },
        [],
    );
    assert_revisions!(
        ReadParams {
            limit: Some(2),
            ..ReadParams::default()
        },
        [0, 2],
    );
    // range.limit 作为兜底上限。
    assert_revisions!(
        ReadParams {
            range: ReadRange {
                from: 0,
                to: None,
                limit: Some(2),
            },
            ..ReadParams::default()
        },
        [0, 2],
    );
    // params.limit 优先于 range.limit。
    assert_revisions!(
        ReadParams {
            limit: Some(1),
            range: ReadRange {
                from: 0,
                to: None,
                limit: Some(2),
            },
            ..ReadParams::default()
        },
        [0],
    );
    // 方向只决定从哪一端截取，结果恒按修订升序。
    assert_revisions!(
        ReadParams {
            limit: Some(2),
            direction: ReadDirection::Backward,
            ..ReadParams::default()
        },
        [4, 1],
    );
    assert_revisions!(
        ReadParams {
            limit: Some(1),
            direction: ReadDirection::Backward,
            ..ReadParams::default()
        },
        [1],
    );
    assert_revisions!(
        ReadParams {
            limit: Some(1),
            ..ReadParams::default()
        },
        [0]
    );
    assert_revisions!(
        ReadParams {
            limit: Some(0),
            ..ReadParams::default()
        },
        []
    );
    // 先过滤再按方向截取。
    assert_revisions!(
        ReadParams {
            select: Some(vec![EntryType::TranscriptMessage]),
            limit: Some(1),
            direction: ReadDirection::Backward,
            ..ReadParams::default()
        },
        [4],
    );
}

/// R34：`skip_file_history_snapshots` 不再被静默忽略——丢弃 FileHistorySnapshot 条目，而且发生在
/// `limit` / 方向截取**之前**。
#[tokio::test]
async fn read_events_honors_skip_file_history_snapshots_before_the_limit() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    // 修订 0：文件历史快照（非链条目，恒在视图里）；修订 1：一条消息。
    let snapshot = json!({
        "type": "file-history-snapshot",
        "messageId": "u-1",
        "snapshot": {
            "messageId": "u-1",
            "trackedFileBackups": {},
            "timestamp": "2026-12-01T12:00:00.000Z",
        },
        "isSnapshotUpdate": false,
    });
    for (entry, expected) in [
        (snapshot, 0),
        (input_value(&user_input(&cwd, Some("u-1"), "hi")), 1),
    ] {
        let receipt = store
            .append_entry(&session, entry, None, None)
            .await
            .unwrap();
        assert_eq!(receipt.revision, expected);
    }
    let target = session_target(&session);
    let skipping = ReadParams {
        opts: ReadOptions {
            skip_file_history_snapshots: true,
            ..ReadOptions::default()
        },
        ..ReadParams::default()
    };

    // 缺省 false：快照照常返回；true：只剩那条消息。
    assert_eq!(
        revisions_with(&store, &target, &ReadParams::default()).await,
        [1, 0]
    );
    let skipped = read(&store, &target, &skipping).await;
    assert_eq!(revisions(&skipped), [1], "the snapshot is dropped");
    assert_eq!(skipped[0].entry["type"], "user");

    // 在 limit 之前过滤：Forward + limit 1 仍是那条消息。若过滤发生在截取之后，取走的首条会是快照、
    // 再被丢掉，结果是 0 条。
    let params = ReadParams {
        limit: Some(1),
        ..skipping.clone()
    };
    assert_eq!(revisions_with(&store, &target, &params).await, [1]);
    // 与 select 互不干扰：只要快照且跳过快照 → 空。
    let params = ReadParams {
        select: Some(vec![EntryType::FileHistorySnapshot]),
        ..skipping
    };
    assert!(revisions_with(&store, &target, &params).await.is_empty());
}

#[tokio::test]
async fn read_events_on_missing_or_agent_without_file_returns_empty() {
    let home = tempdir();
    let store = store(home.path());
    let known = sid();
    store
        .create_transcripts(&known, working_dir(), None)
        .await
        .unwrap();
    let unknown = sid();

    // 从未创建、盘上也没有文件：空，不是错误。
    assert!(
        read(&store, &session_target(&unknown), &ReadParams::default())
            .await
            .is_empty()
    );
    // 已创建但没有条目。
    assert!(
        read(&store, &session_target(&known), &ReadParams::default())
            .await
            .is_empty()
    );
    // 子代理文件不存在 / 显式路径不存在。
    assert!(
        read(
            &store,
            &agent_target(&known, "a1b2", None),
            &ReadParams::default()
        )
        .await
        .is_empty()
    );
    assert!(
        read(
            &store,
            &agent_target(
                &known,
                "a1b2",
                Some(home.path().join("nowhere").join("agent.v2.jsonl"))
            ),
            &ReadParams::default()
        )
        .await
        .is_empty()
    );
    assert!(
        read(
            &store,
            &agent_target(&unknown, "a1b2", None),
            &ReadParams::default()
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn invalid_session_id_returns_backend_unavailable_for_every_operation() {
    let home = tempdir();
    let store = store(home.path());
    let bad = SessionId::from("../..");
    let entry = input_value(&user_input("/w", None, "x"));

    assert_unavailable(
        store.create_transcripts(&bad, working_dir(), None).await,
        &bad,
    );
    assert_unavailable(
        store.append_entry(&bad, entry.clone(), None, None).await,
        &bad,
    );
    assert_unavailable(
        store
            .read_events(&session_target(&bad), &ReadParams::default())
            .await,
        &bad,
    );
    assert_unavailable(
        store
            .read_events(&agent_target(&bad, "a1b2", None), &ReadParams::default())
            .await,
        &bad,
    );
    assert_unavailable(store.flush(&bad).await, &bad);
    assert_unavailable(store.delete_transcript(&bad, true).await, &bad);
    assert_unavailable(store.delete_transcript(&bad, false).await, &bad);
    // list 不涉及会话 ID，不受影响。
    assert!(store.list_transcripts(None).await.unwrap().is_empty());

    // 非法 ID 不触碰磁盘：projects 根目录都未被创建。
    assert!(!home.path().join("projects").exists());
}

#[tokio::test]
async fn invalid_ids_are_rejected_before_any_path_scan() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    // 非法 agent_id：Err(BackendError) 而非 Ok(empty)——扫描之前就拒绝。
    let rejected = store
        .read_events(
            &agent_target(&session, "../x", None),
            &ReadParams::default(),
        )
        .await;
    assert!(
        matches!(
            &rejected,
            Err(TranscriptError::BackendError { session_id, reason })
                if session_id.is_empty() && reason.contains("../x")
        ),
        "got {rejected:?}"
    );
    // 显式路径不豁免会话 ID 校验。
    let bad = SessionId::from("../..");
    assert_unavailable(
        store
            .read_events(
                &agent_target(&bad, "a1b2", Some(home.path().join("x.v2.jsonl"))),
                &ReadParams::default(),
            )
            .await,
        &bad,
    );

    let before = collect_paths(home.path());
    assert_unavailable(
        store
            .append_entry(&bad, input_value(&user_input(&cwd, None, "x")), None, None)
            .await,
        &bad,
    );
    // 子代理旁链条目带非法 agent_id：同样在拼接路径之前拒绝。
    let bad_agent = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-x"), 0, "../x", "x")),
            None,
            None,
        )
        .await;
    assert!(
        matches!(
            &bad_agent,
            Err(TranscriptError::BackendError { session_id, reason })
                if session_id.is_empty() && reason.contains("../x")
        ),
        "got {bad_agent:?}"
    );
    let after = collect_paths(home.path());
    assert_eq!(after, before, "非法 ID 不得在磁盘上留下任何东西");
    let projects_root = home.path().join("projects");
    assert!(
        after.iter().all(|path| path.starts_with(&projects_root)),
        "projects_root 之外无任何文件"
    );

    // 未登记、盘上带半行的会话：被拒的 append（坏 agent_id）发生在定位 / 采纳 / 修复之前——
    // 文件逐字节不变、会话不被登记；随后的 read 仍走一次全新采纳（把半行修掉）。
    let unregistered = sid();
    let file = write_session_with_partial_tail(home.path(), &unregistered);
    let bytes_before = fs::read(&file).unwrap();
    let rejected = store
        .append_entry(
            &unregistered,
            input_value(&sidechain_input(&cwd, Some("s-x"), 0, "../x", "x")),
            None,
            None,
        )
        .await;
    assert!(
        matches!(&rejected, Err(TranscriptError::BackendError { .. })),
        "got {rejected:?}"
    );
    assert_eq!(
        fs::read(&file).unwrap(),
        bytes_before,
        "被拒的条目不得改动盘上文件（半行原样保留）"
    );
    let adopted = read(
        &store,
        &session_target(&unregistered),
        &ReadParams::default(),
    )
    .await;
    assert_eq!(uuids(&adopted), ["u-1", "u-2"]);
    assert_eq!(
        newline_count(&file),
        2,
        "随后的 read 仍走全新采纳并修复半行"
    );
}

// ---- 删除 ----

#[tokio::test]
async fn delete_awaiting_reports_removed_and_removes_session_dir() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    let sibling = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .create_transcripts(&sibling, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("m-1"), "main")),
            None,
            None,
        )
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side")),
            None,
            None,
        )
        .await
        .unwrap();
    store
        .append_entry(
            &sibling,
            input_value(&user_input(&cwd, Some("k-1"), "keep")),
            None,
            None,
        )
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());
    let dir = session_dir(home.path(), working_dir(), session.as_str());
    let sibling_file = session_file(home.path(), working_dir(), sibling.as_str());
    assert!(agent_file(home.path(), working_dir(), session.as_str(), "a1").exists());
    assert!(dir.is_dir());

    let report = store.delete_transcript(&session, true).await.unwrap();
    assert_eq!(report.session_id, session.as_str());
    assert_eq!(report.unflushed_count, 0);
    assert_eq!(report.file_removed, Some(true));
    assert!(report.awaited);
    assert!(!file.exists());
    assert!(!dir.exists(), "会话目录（含 subagents）一并移除");
    assert!(sibling_file.exists(), "同一项目下的其他会话不受影响");
    assert!(
        project_dir(home.path(), working_dir()).is_dir(),
        "项目目录本身保留"
    );

    let listed = store.list_transcripts(None).await.unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|summary| summary.session_id.as_str())
            .collect::<Vec<_>>(),
        [sibling.as_str()]
    );
    assert!(
        read(&store, &session_target(&session), &ReadParams::default())
            .await
            .is_empty()
    );
    assert!(matches!(
        store
            .append_entry(
                &session,
                input_value(&user_input(&cwd, None, "b")),
                None,
                None
            )
            .await,
        Err(TranscriptError::DeleteFenced { .. })
    ));
}

#[tokio::test]
async fn delete_fire_and_forget_reports_unconfirmed_then_removes() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "a")),
            None,
            None,
        )
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side")),
            None,
            None,
        )
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());
    let dir = session_dir(home.path(), working_dir(), session.as_str());
    assert!(file.exists() && dir.exists());

    let report = store.delete_transcript(&session, false).await.unwrap();
    assert_eq!(report.unflushed_count, 0);
    assert_eq!(report.file_removed, None, "fire-and-forget 尚未确认");
    assert!(!report.awaited);

    // 后台任务随后完成删除（unlink 在阻塞线程上，需要让出执行）。
    for _ in 0..500 {
        if !file.exists() && !dir.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!file.exists());
    assert!(!dir.exists());
    assert!(store.list_transcripts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn delete_counts_queued_entries_as_unflushed_and_fences_their_appends() {
    let home = tempdir();
    let store = Arc::new(slow_store(home.path()));
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());
    let pending = {
        let store = Arc::clone(&store);
        let session = session.clone();
        let entry = input_value(&user_input(&cwd, Some("u-1"), "queued"));
        tokio::spawn(async move { store.append_entry(&session, entry, None, None).await })
    };
    // 慢定时器下条目只入队不写出；等它入队完成。
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fs::metadata(&file).unwrap().len(), 0);

    let report = store.delete_transcript(&session, true).await.unwrap();
    assert_eq!(
        report.unflushed_count, 1,
        "被栅栏丢弃的排队条目计入未刷新数"
    );
    assert_eq!(report.file_removed, Some(true), "create 落的空文件被移除");
    assert!(!file.exists());
    // 栅栏必须丢弃排队批次并回执：若只是留在队列里，这个 await 会一直挂着。
    let fenced = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("queued append must be settled by the delete fence")
        .unwrap();
    assert!(matches!(
        fenced,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));
}

#[tokio::test]
async fn delete_of_unknown_session_fences_it_without_spawning() {
    let home = tempdir();
    let store = store(home.path());
    let awaited = sid();
    let unawaited = sid();

    let report = store.delete_transcript(&awaited, true).await.unwrap();
    assert_eq!(report.session_id, awaited.as_str());
    assert_eq!(report.unflushed_count, 0);
    assert_eq!(report.file_removed, Some(false), "会话不存在");
    assert!(report.awaited);

    let report = store.delete_transcript(&unawaited, false).await.unwrap();
    assert_eq!(report.unflushed_count, 0);
    assert_eq!(report.file_removed, None);
    assert!(!report.awaited);

    // 栅栏不可逆：之后对该会话的创建与追加都被拒。
    assert!(matches!(
        store.create_transcripts(&awaited, working_dir(), None).await,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == awaited.as_str()
    ));
    assert!(matches!(
        store
            .append_entry(&awaited, input_value(&user_input("/w", None, "x")), None, None)
            .await,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == awaited.as_str()
    ));
    assert!(!session_file(home.path(), working_dir(), awaited.as_str()).exists());
    assert!(store.list_transcripts(None).await.unwrap().is_empty());
}

/// 轮询直到 `condition` 成立；最多 5 s，超时即 panic。
async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 删除栅栏对采纳路径同样生效：fire-and-forget 删除之后、后台 unlink 落地之前，盘上文件还在——
/// read 不得把它"采纳"回来（`Ok([])`），flush 不得排空它（`DeleteFenced`）；后台删除落地后列表为空、
/// 文件不复活（没有幽灵的 0 条消息会话）。
#[tokio::test]
async fn deleted_session_is_not_adopted_by_reads_or_flushes() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "one")),
            None,
            None,
        )
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert!(file.is_file());

    let report = store.delete_transcript(&session, false).await.unwrap();
    assert_eq!(report.file_removed, None, "后台删除尚未确认");
    // 后台任务还没得到执行（本任务尚未让出）：文件仍在盘上，正是"被采纳回来"的风险窗口。
    assert!(file.is_file(), "前提：后台 unlink 尚未落地");
    assert!(
        read(&store, &session_target(&session), &ReadParams::default())
            .await
            .is_empty()
    );
    assert!(matches!(
        store.flush(&session).await,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));

    // 后台删除落地后：列表为空，文件没有被采纳路径的 ensure 复活。
    wait_until("background unlink", || !file.exists()).await;
    assert!(store.list_transcripts(None).await.unwrap().is_empty());
    // 之后的 read / flush 仍被栅栏拒绝，文件不会复活。
    assert!(
        read(&store, &session_target(&session), &ReadParams::default())
            .await
            .is_empty()
    );
    assert!(matches!(
        store.flush(&session).await,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));
    assert!(!file.exists());
    assert!(store.list_transcripts(None).await.unwrap().is_empty());
}

/// 删除方找不到文件（会话从未落盘）时无法在写队列栅栏，只能靠删除标记：之后对它的追加、读取、
/// flush、创建全部按栅栏处理，盘上永远不出现文件。
#[tokio::test]
async fn append_on_an_unlocated_deleted_session_lands_nothing() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert!(!file.exists());

    let report = store.delete_transcript(&session, false).await.unwrap();
    assert_eq!(report.file_removed, None);
    assert_eq!(report.unflushed_count, 0);

    let fenced = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "one")),
            None,
            None,
        )
        .await;
    assert!(matches!(
        fenced,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));
    assert!(
        read(&store, &session_target(&session), &ReadParams::default())
            .await
            .is_empty()
    );
    assert!(matches!(
        store.flush(&session).await,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));
    assert!(matches!(
        store.create_transcripts(&session, working_dir(), None).await,
        Err(TranscriptError::DeleteFenced { session_id }) if session_id == session.as_str()
    ));
    // 入队定时器为 0：任何入队的行都会立刻写出。多次让出执行后盘上仍一无所有 = 没有行落地。
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(
        collect_paths(home.path()).is_empty(),
        "被栅栏的追加不得落地任何行"
    );
    assert!(store.list_transcripts(None).await.unwrap().is_empty());
}

// ---- 列表 ----

#[tokio::test]
async fn list_transcripts_scans_all_projects_newest_first() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let (cwd_a, cwd_b) = (Path::new("/w/a"), Path::new("/w/b"));
    let session_a = sid();
    let session_b = sid();
    for session in [&session_a, &session_b] {
        let working_directory = if session == &session_a { cwd_a } else { cwd_b };
        store
            .create_transcripts(session, working_directory, None)
            .await
            .unwrap();
    }
    for input in [
        message_input(&cwd, MessageType::User, None, 0, "first A"),
        assistant_input(&cwd, None, 1, "reply A"),
    ] {
        store
            .append_entry(&session_a, input_value(&input), None, None)
            .await
            .unwrap();
    }
    let receipt_b = store
        .append_entry(
            &session_b,
            input_value(&message_input(&cwd, MessageType::User, None, 10, "first B")),
            None,
            None,
        )
        .await
        .unwrap();

    let listed = store.list_transcripts(None).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        position(&listed, &session_b) < position(&listed, &session_a),
        "按 updated_at 降序"
    );
    let a = &listed[position(&listed, &session_a)];
    let b = &listed[position(&listed, &session_b)];
    assert_eq!(a.message_count, 2);
    assert_eq!(b.message_count, 1);
    assert_eq!(a.first_prompt.as_deref(), Some("first A"));
    assert_eq!(b.first_prompt.as_deref(), Some("first B"));
    assert_eq!((a.created_at, a.updated_at), (epoch_ms(0), epoch_ms(1)));
    assert_eq!((b.created_at, b.updated_at), (epoch_ms(10), epoch_ms(10)));
    assert_eq!(
        a.file_size,
        fs::metadata(session_file(home.path(), cwd_a, session_a.as_str()))
            .unwrap()
            .len()
    );
    assert_eq!(
        b.file_size,
        fs::metadata(session_file(home.path(), cwd_b, session_b.as_str()))
            .unwrap()
            .len()
    );
    assert_eq!(receipt_b.revision, 0, "两个项目目录互不干扰");

    let limited = store.list_transcripts(Some(1)).await.unwrap();
    assert_eq!(
        limited
            .iter()
            .map(|summary| summary.session_id.as_str())
            .collect::<Vec<_>>(),
        [session_b.as_str()]
    );
    assert!(store.list_transcripts(Some(0)).await.unwrap().is_empty());

    // 刚创建、尚无条目的会话也列出（0 条消息）。
    let empty = sid();
    store.create_transcripts(&empty, cwd_a, None).await.unwrap();
    let listed = store.list_transcripts(None).await.unwrap();
    assert_eq!(listed.len(), 3);
    let summary = &listed[position(&listed, &empty)];
    assert_eq!(summary.message_count, 0);
    assert!(summary.first_prompt.is_none());
}

// ---- 子代理 ----

#[tokio::test]
async fn sidechain_message_routes_to_agent_file_and_reads_via_agent_target() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let main_file = session_file(home.path(), working_dir(), session.as_str());
    let agent_a1 = agent_file(home.path(), working_dir(), session.as_str(), "a1");

    let first = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side one")),
            None,
            None,
        )
        .await
        .unwrap();
    let second = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-2"), 1, "a1", "side two")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        (first.revision, second.revision),
        (0, 1),
        "子代理链独立计数"
    );
    let main = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("m-1"), "main")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(main.revision, 0, "主链游标与修订不受旁链条目影响");

    let main_lines = lines(&main_file);
    assert_eq!(uuids_of_lines(&main_lines), ["m-1"]);
    assert!(main_lines[0].get("parentUuid").is_none());
    let agent_lines = lines(&agent_a1);
    assert_eq!(uuids_of_lines(&agent_lines), ["s-1", "s-2"]);
    assert_eq!(agent_lines[0]["isSidechain"], true);
    assert_eq!(agent_lines[0]["agentId"], "a1");
    assert!(agent_lines[0].get("parentUuid").is_none());

    assert_eq!(
        uuids(&read(&store, &session_target(&session), &ReadParams::default()).await),
        ["m-1"]
    );
    let via_scan = read(
        &store,
        &agent_target(&session, "a1", None),
        &ReadParams::default(),
    )
    .await;
    assert_eq!(uuids(&via_scan), ["s-1", "s-2"]);
    assert_eq!(revisions(&via_scan), [0, 1]);
    let explicit = read(
        &store,
        &agent_target(&session, "a1", Some(agent_a1.clone())),
        &ReadParams::default(),
    )
    .await;
    assert_eq!(uuids(&explicit), ["s-1", "s-2"]);
    let last = read(
        &store,
        &agent_target(&session, "a1", None),
        &ReadParams {
            limit: Some(1),
            direction: ReadDirection::Backward,
            ..ReadParams::default()
        },
    )
    .await;
    assert_eq!(uuids(&last), ["s-2"]);

    // 去重按代理隔离：a2 可以用 a1 已写过的 uuid，a1 自己重复则跳过。
    let other_agent = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a2", "other")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(other_agent.revision, 0);
    assert_eq!(
        uuids_of_lines(&lines(&agent_file(
            home.path(),
            working_dir(),
            session.as_str(),
            "a2"
        ))),
        ["s-1"]
    );
    let duplicate = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 2, "a1", "again")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!((duplicate.revision, duplicate.uuid.as_str()), (0, "s-1"));
    assert_eq!(lines(&agent_a1).len(), 2);
    assert_eq!(lines(&main_file).len(), 1);

    // 子代理文件全部落在会话目录下；主文件仍在项目目录。
    let subagents = session_dir(home.path(), working_dir(), session.as_str()).join("subagents");
    let mut listed = fs::read_dir(&subagents)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    listed.sort();
    assert_eq!(listed, ["agent-a1.v2.jsonl", "agent-a2.v2.jsonl"]);
}

#[tokio::test]
async fn sidechain_without_agent_id_goes_to_the_main_chain() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();

    let first = store
        .append_entry(
            &session,
            input_value(&sidechain_without_agent_input(
                &cwd,
                Some("w-1"),
                "no agent",
            )),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(first.revision, 0);
    let second = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("w-2"), 1, "", "empty agent")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(second.revision, 1, "空 agentId 同样走主链");

    let on_disk = lines(&session_file(home.path(), working_dir(), session.as_str()));
    assert_eq!(uuids_of_lines(&on_disk), ["w-1", "w-2"]);
    assert!(
        !session_dir(home.path(), working_dir(), session.as_str()).exists(),
        "没有创建子代理目录"
    );
}

// ---- 采纳、缓存与修复 ----

#[tokio::test]
async fn adopts_existing_session_file_and_continues_revision() {
    let home = tempdir();
    let session = sid();
    {
        let store = store(home.path());
        store
            .create_transcripts(&session, working_dir(), None)
            .await
            .unwrap();
        for uuid in ["u-1", "u-2", "u-3"] {
            store
                .append_entry(
                    &session,
                    input_value(&user_input("/w", Some(uuid), uuid)),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        store.flush(&session).await.unwrap();
    }
    // store B：同一 config_home，未经 create 直接访问。
    let store = store(home.path());
    let file = session_file(home.path(), working_dir(), session.as_str());
    let before = read(&store, &session_target(&session), &ReadParams::default()).await;
    assert_eq!(uuids(&before), ["u-1", "u-2", "u-3"]);

    let receipt = store
        .append_entry(
            &session,
            input_value(&user_input("/w", None, "four")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.entry_seq, 3);
    assert_eq!(receipt.revision, 3, "修订从盘上条数续接");
    assert_eq!(receipt.receipt_id, format!("{}:3", session.as_str()));
    let on_disk = lines(&file);
    assert_eq!(on_disk.len(), 4);
    assert_eq!(on_disk[3]["uuid"], receipt.uuid);
    store.flush(&session).await.unwrap();
    assert_eq!(
        read(&store, &session_target(&session), &ReadParams::default())
            .await
            .len(),
        4
    );

    // 盘上没有文件的会话：不可用，而不是新建。
    let unknown = sid();
    assert_unavailable(
        store
            .append_entry(
                &unknown,
                input_value(&user_input("/w", None, "x")),
                None,
                None,
            )
            .await,
        &unknown,
    );
    assert_unavailable(store.flush(&unknown).await, &unknown);
    assert!(!session_file(home.path(), working_dir(), unknown.as_str()).exists());
}

/// 采纳的会话没有 `create_transcripts` 给过的工作目录：会话目录必须由主文件的位置推导为
/// `{project_dir}/{sid}/`（与 `Layout::session_dir` 一致）。若推导成项目目录本身，子代理文件会
/// 写错位置，删除会殃及同项目的其他会话。
#[tokio::test]
async fn adopted_session_derives_its_session_dir_from_the_main_file() {
    let home = tempdir();
    let session = sid();
    let sibling = sid();
    {
        let store = store(home.path());
        for target in [&session, &sibling] {
            store
                .create_transcripts(target, working_dir(), None)
                .await
                .unwrap();
            store
                .append_entry(
                    target,
                    input_value(&user_input("/w", Some("u-1"), "one")),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
    }
    // store B 未经 create：追加即采纳。
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let adopted = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, None, "two")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(adopted.revision, 1);
    let side = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(side.revision, 0);

    // 子代理文件落在会话目录之下，而不是项目目录之下。
    assert!(
        agent_file(home.path(), working_dir(), session.as_str(), "a1").is_file(),
        "agent file must be {{project_dir}}/{{sid}}/subagents/agent-a1.v2.jsonl"
    );
    assert!(
        !project_dir(home.path(), working_dir())
            .join("subagents")
            .exists()
    );
    let via_target = read(
        &store,
        &agent_target(&session, "a1", None),
        &ReadParams::default(),
    )
    .await;
    assert_eq!(uuids(&via_target), ["s-1"]);

    // 删除只移除该会话的文件与目录：同项目的 sibling 必须存活。
    let report = store.delete_transcript(&session, true).await.unwrap();
    assert_eq!(report.file_removed, Some(true));
    assert!(!session_file(home.path(), working_dir(), session.as_str()).exists());
    assert!(!session_dir(home.path(), working_dir(), session.as_str()).exists());
    assert!(
        session_file(home.path(), working_dir(), sibling.as_str()).is_file(),
        "采纳会话的目录推导错误会殃及同项目的其他会话"
    );
    assert!(project_dir(home.path(), working_dir()).is_dir());
}

/// 崩溃留下的末尾半行：三条采纳路径（append / read / flush）都必须先把它修掉，否则追加的新行会接在
/// 半行后面、整行不可解析而丢失。
#[tokio::test]
async fn adoption_repairs_a_trailing_partial_line() {
    let home = tempdir();

    // 经 append_entry 采纳。
    let via_append = sid();
    let file = write_session_with_partial_tail(home.path(), &via_append);
    let appending = store(home.path());
    let receipt = appending
        .append_entry(
            &via_append,
            input_value(&user_input("/w", Some("u-3"), "three")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.revision, 2, "半行不占修订号");
    appending.flush(&via_append).await.unwrap();
    assert_lines(&file, ["u-1", "u-2", "u-3"]);
    assert_eq!(
        uuids(
            &read(
                &appending,
                &session_target(&via_append),
                &ReadParams::default()
            )
            .await
        ),
        ["u-1", "u-2", "u-3"]
    );

    // 经 read_events 采纳：读本身就能看到半行被修掉（文件变成两条完整行）。
    let via_read = sid();
    let file = write_session_with_partial_tail(home.path(), &via_read);
    let reading = store(home.path());
    assert_eq!(
        uuids(&read(&reading, &session_target(&via_read), &ReadParams::default()).await),
        ["u-1", "u-2"]
    );
    assert_eq!(newline_count(&file), 2, "读路径的采纳同样修复半行");
    let receipt = reading
        .append_entry(
            &via_read,
            input_value(&user_input("/w", Some("u-3"), "three")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.revision, 2);
    assert_lines(&file, ["u-1", "u-2", "u-3"]);

    // 经 flush 采纳。
    let via_flush = sid();
    let file = write_session_with_partial_tail(home.path(), &via_flush);
    let flushing = store(home.path());
    flushing.flush(&via_flush).await.unwrap();
    assert_eq!(newline_count(&file), 2, "flush 路径的采纳同样修复半行");
    let receipt = flushing
        .append_entry(
            &via_flush,
            input_value(&user_input("/w", Some("u-3"), "three")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.revision, 2);
    assert_lines(&file, ["u-1", "u-2", "u-3"]);
}

/// 子代理文件没有 create_transcripts：首次旁链追加前同样修复末尾半行。
#[tokio::test]
async fn sidechain_append_repairs_a_trailing_partial_line_in_the_agent_file() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let agent = agent_file(home.path(), working_dir(), session.as_str(), "a1");
    fs::create_dir_all(agent.parent().unwrap()).unwrap();
    fs::write(
        &agent,
        format!("{}\n{{\"type\":\"use", with_format(&disk_line("s-1", None))),
    )
    .unwrap();

    let receipt = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-2"), 1, "a1", "two")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.revision, 1, "子代理链从盘上那 1 条续接");
    assert_eq!(newline_count(&agent), 2);
    let records = read(
        &store,
        &agent_target(&session, "a1", None),
        &ReadParams::default(),
    )
    .await;
    assert_eq!(uuids(&records), ["s-1", "s-2"]);
}

/// `flush(sid)` 覆盖会话的子代理文件：慢定时器下只入队的旁链条目被 flush 排空，不必等定时器。
#[tokio::test]
async fn flush_covers_the_sessions_sidechain_files() {
    let home = tempdir();
    let store = Arc::new(slow_store(home.path()));
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let agent = agent_file(home.path(), working_dir(), session.as_str(), "a1");
    let pending = {
        let store = Arc::clone(&store);
        let session = session.clone();
        let entry = input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side"));
        tokio::spawn(async move { store.append_entry(&session, entry, None, None).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    // 已写出的行数（文件尚未落盘时按 0 计）：首次旁链写入前文件已被准备好（空文件），但行还没写出。
    let written_lines = || {
        fs::read(&agent).map_or(0, |bytes| {
            bytes.iter().filter(|&&byte| byte == b'\n').count()
        })
    };
    assert_eq!(written_lines(), 0, "慢定时器下条目只入队不写出");

    store.flush(&session).await.unwrap();
    assert_eq!(written_lines(), 1, "flush 排空了子代理文件的写队列");
    assert_eq!(uuids_of_lines(&lines(&agent)), ["s-1"]);
    let receipt = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("flush must settle the queued sidechain append")
        .unwrap()
        .unwrap();
    assert_eq!((receipt.revision, receipt.uuid.as_str()), (0, "s-1"));
}

#[tokio::test]
async fn external_append_is_visible_to_a_cached_reader() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-1"), "one")),
            None,
            None,
        )
        .await
        .unwrap();
    let target = session_target(&session);
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert_eq!(read(&store, &target, &ReadParams::default()).await.len(), 1);
    assert_eq!(
        read(&store, &target, &ReadParams::default()).await.len(),
        1,
        "第二次命中缓存"
    );

    // 外部进程追加一条合法记录（size 与 mtime 都变）。
    let external = json!({
        "type": "user",
        "uuid": "ext-1",
        "parentUuid": "u-1",
        "timestamp": "2026-12-01T12:00:05.000Z",
        "cwd": "/elsewhere",
        "message": { "content": "external" },
    });
    let mut writer = OpenOptions::new().append(true).open(&file).unwrap();
    writeln!(writer, "{external}").unwrap();
    drop(writer);

    let after = read(&store, &target, &ReadParams::default()).await;
    assert_eq!(uuids(&after), ["u-1", "ext-1"]);
    assert_eq!(after[1].created_at, epoch_ms(5));
    assert_eq!(read(&store, &target, &ReadParams::default()).await.len(), 2);

    // 外部清空同样可见（空结果不缓存）。
    fs::write(&file, "").unwrap();
    assert!(
        read(&store, &target, &ReadParams::default())
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn create_repairs_trailing_partial_line() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let dir = working_dir();

    let complete = |uuid: &str, text: &str| {
        json!({
            "type": "user",
            "uuid": uuid,
            "timestamp": "2026-12-01T12:00:00.000Z",
            "cwd": "/w",
            "message": { "content": text },
        })
        .to_string()
    };

    // (a) 完整行 + 末尾半行 → 只保留完整行。
    let a = sid();
    let file_a = session_file(home.path(), dir, a.as_str());
    fs::create_dir_all(file_a.parent().unwrap()).unwrap();
    fs::write(
        &file_a,
        format!("{}\n{{\"type\":\"use", with_format(&complete("a-1", "one"))),
    )
    .unwrap();
    // (b) 以换行结尾 → 原样。
    let b = sid();
    let file_b = session_file(home.path(), dir, b.as_str());
    let intact = format!(
        "{}\n{}\n",
        with_format(&complete("b-1", "one")),
        complete("b-2", "two")
    );
    fs::write(&file_b, &intact).unwrap();
    // (c) 全文件无换行且非空 → 清空。
    let c = sid();
    let file_c = session_file(home.path(), dir, c.as_str());
    fs::write(&file_c, with_format("{\"type\":\"user\",\"uuid\":\"c-1\"}")).unwrap();
    // (d) 空文件 → 原样。
    let d = sid();
    let file_d = session_file(home.path(), dir, d.as_str());
    fs::write(&file_d, "").unwrap();
    // (e) 大文件 + 超过一个扫描块（64KB）的末尾半行：反向扫描要跨块。
    let e = sid();
    let file_e = session_file(home.path(), dir, e.as_str());
    let mut big = String::new();
    for index in 0..1000 {
        let line = complete(&format!("big-{index}"), &"x".repeat(200));
        // 第一条条目声明格式版本。
        big.push_str(&if index == 0 { with_format(&line) } else { line });
        big.push('\n');
    }
    fs::write(&file_e, format!("{big}{}", "x".repeat(100 * 1024))).unwrap();

    for session in [&a, &b, &c, &d, &e] {
        store.create_transcripts(session, dir, None).await.unwrap();
    }
    assert_eq!(
        fs::read_to_string(&file_a).unwrap(),
        format!("{}\n", with_format(&complete("a-1", "one")))
    );
    assert_eq!(fs::read_to_string(&file_b).unwrap(), intact);
    assert_eq!(&fs::read(&file_c).unwrap(), b"");
    assert_eq!(&fs::read(&file_d).unwrap(), b"");
    assert_eq!(fs::read_to_string(&file_e).unwrap(), big);

    // 修复后读取与追加都从实际条数续接。
    let everything = ReadParams {
        opts: ReadOptions {
            keep_dead_branches: true,
            ..ReadOptions::default()
        },
        ..ReadParams::default()
    };
    assert_eq!(
        read(&store, &session_target(&e), &everything).await.len(),
        1000
    );
    let receipt = store
        .append_entry(
            &e,
            input_value(&user_input(&cwd, None, "after repair")),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.revision, 1000);
    let after = lines(&file_e);
    assert_eq!(after.len(), 1001);

    // 会话文件路径被目录占位 / 项目目录被普通文件占位：IO 错误。
    let occupied = sid();
    fs::create_dir_all(session_file(home.path(), dir, occupied.as_str())).unwrap();
    assert_io_error(
        store.create_transcripts(&occupied, dir, None).await,
        &occupied,
    );
    let other_dir = Path::new("/w/other");
    fs::write(project_dir(home.path(), other_dir), "not a directory").unwrap();
    let blocked = sid();
    assert_io_error(
        store.create_transcripts(&blocked, other_dir, None).await,
        &blocked,
    );
}

/// 禁用持久化时 create/append 明确拒绝，既不落盘，也不伪造修订或幂等回执。
#[tokio::test]
async fn persistence_disabled_touches_no_disk() {
    let home = tempdir();
    let mut cfg = JsonlStoreConfig::new(home.path());
    cfg.persistence_enabled = false;
    let store = JsonlStore::new(cfg);
    let cwd = entry_cwd(home.path());
    let session = sid();
    assert_unavailable(
        store
            .create_transcripts(&session, working_dir(), None)
            .await,
        &session,
    );
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert!(
        !file.exists(),
        "persistence 关闭时 create_transcripts 不建文件"
    );
    assert!(
        !home.path().join("projects").exists(),
        "也不建任何目录：config_home/projects 不得出现"
    );
    assert_eq!(
        collect_paths(home.path()),
        Vec::<PathBuf>::new(),
        "config_home 下一无所有"
    );

    let failed = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, None, "hi")),
            None,
            Some("disabled-op".into()),
        )
        .await;
    assert_unavailable(failed, &session);

    // 重复幂等键也必须失败；不会被前次拒绝伪造为成功回执。
    let own = store
        .append_entry(
            &session,
            input_value(&user_input(&cwd, Some("u-2"), "again")),
            Some(7),
            Some("disabled-op".into()),
        )
        .await;
    assert_unavailable(own, &session);
    assert!(!file.exists(), "不写盘");

    // 读缺失文件：Ok([])，不是错误；盘上没有文件，列表为空。
    assert!(
        read(&store, &session_target(&session), &ReadParams::default())
            .await
            .is_empty()
    );
    assert!(
        store.list_transcripts(None).await.unwrap().is_empty(),
        "persistence 关闭时没有落盘的转录可列"
    );

    // 旁链条目同样不写盘：子代理文件（及其目录）根本不被创建。
    let side = store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side")),
            None,
            None,
        )
        .await;
    assert_unavailable(side, &session);
    assert!(
        !session_dir(home.path(), working_dir(), session.as_str()).exists(),
        "persistence 关闭时首次旁链追加不得创建 subagents/ 目录"
    );

    // 未登记虚假的内存会话：flush 依照已有语义报 BackendUnavailable。
    assert_unavailable(store.flush(&session).await, &session);
    assert!(!file.exists(), "flush 不建文件");
    // 从未创建、盘上也没有文件的会话：flush 找不到可排空的东西，照旧 BackendUnavailable。
    let unknown = sid();
    assert_unavailable(store.flush(&unknown).await, &unknown);

    // 删除未知会话仍确认"未移除"，盘上依旧一无所有。
    let report = store.delete_transcript(&session, true).await.unwrap();
    assert_eq!(report.file_removed, Some(false), "没有落盘的文件可移除");
    assert_eq!(collect_paths(home.path()), Vec::<PathBuf>::new());

    // 既有文件：拒绝 append 时不采纳、不修复盘上的半行。
    let via_append = sid();
    let file = write_session_with_partial_tail(home.path(), &via_append);
    let bytes_before = fs::read(&file).unwrap();
    let receipt = store
        .append_entry(
            &via_append,
            input_value(&user_input(&cwd, None, "three")),
            None,
            None,
        )
        .await;
    assert_unavailable(receipt, &via_append);
    assert_eq!(
        fs::read(&file).unwrap(),
        bytes_before,
        "persistence 关闭时采纳不改盘上文件"
    );

    // 经 read_events 采纳：读到的是两条完整行，盘上的半行原样保留。
    let via_read = sid();
    let file = write_session_with_partial_tail(home.path(), &via_read);
    let bytes_before = fs::read(&file).unwrap();
    assert_eq!(
        uuids(&read(&store, &session_target(&via_read), &ReadParams::default()).await),
        ["u-1", "u-2"]
    );
    assert_eq!(
        fs::read(&file).unwrap(),
        bytes_before,
        "persistence 关闭时读路径的采纳同样不修复半行"
    );
    // 删除保留已有语义：读到的旧会话仍可删除其盘上文件。
    let report = store.delete_transcript(&via_read, true).await.unwrap();
    assert_eq!(report.file_removed, Some(true));
    assert!(!file.exists());
}

#[tokio::test]
async fn flush_returns_io_error_when_target_directory_is_a_file() {
    let home = tempdir();
    let store = Arc::new(slow_store(home.path()));
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());
    let pending = {
        let store = Arc::clone(&store);
        let session = session.clone();
        let entry = input_value(&user_input(&cwd, Some("u-1"), "queued"));
        tokio::spawn(async move { store.append_entry(&session, entry, None, None).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        fs::metadata(&file).unwrap().len(),
        0,
        "慢定时器下条目只入队不写出"
    );

    // 把项目目录换成普通文件：写出时父目录无法创建 / 打开。
    let project = file.parent().unwrap().to_path_buf();
    fs::rename(&project, home.path().join("moved-project")).unwrap();
    fs::write(&project, "not a directory").unwrap();

    assert_io_error(store.flush(&session).await, &session);
    let settled = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("flush must settle the queued append")
        .unwrap();
    assert!(
        matches!(settled, Err(TranscriptError::IoError { .. })),
        "排队的追加同样以 IO 错误回执，got {settled:?}"
    );
    // 失败批次不回队、不重试：之后的 flush 不再报错。
    store.flush(&session).await.unwrap();
}

// ---- 删除栅栏与并发 ----

/// A7：子代理转录的读取同样受删除栅栏约束。fire-and-forget 删除之后、后台 unlink 落地之前盘上文件还在，
/// 不带显式路径的 Agent 读取不得把它读出来（原先只有 Session 目标查 `deleted`）。裁定把检查限定在
/// "不带显式路径"：显式路径是调用方点名的文件（跨会话恢复），这里不对它做断言。
#[tokio::test]
async fn agent_read_of_a_deleted_session_is_empty_even_before_the_unlink_lands() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(
            &session,
            input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side")),
            None,
            None,
        )
        .await
        .unwrap();
    let agent = agent_file(home.path(), working_dir(), session.as_str(), "a1");
    assert_eq!(
        uuids(
            &read(
                &store,
                &agent_target(&session, "a1", None),
                &ReadParams::default()
            )
            .await
        ),
        ["s-1"],
        "前提：删除前读得到子代理转录"
    );

    let report = store.delete_transcript(&session, false).await.unwrap();
    assert_eq!(report.file_removed, None, "后台删除尚未确认");
    assert!(agent.is_file(), "前提：后台 unlink 尚未落地");

    // 会话已删：Ok([])，不是把还躺在盘上的文件读出来。
    assert!(
        read(
            &store,
            &agent_target(&session, "a1", None),
            &ReadParams::default()
        )
        .await
        .is_empty(),
        "an agent read of a deleted session must be fenced"
    );
    // 后台删除落地后文件消失，读取依旧为空。
    wait_until("background unlink", || !agent.exists()).await;
    assert!(
        read(
            &store,
            &agent_target(&session, "a1", None),
            &ReadParams::default()
        )
        .await
        .is_empty()
    );
}

/// A7：已登记会话的文件可能正有写队列的批次在追加。再次 `create_transcripts` 要修复它的末尾半行，
/// 修复前必须先等在途 drain 写完——截断若撞上写到一半的行，会切掉它的前半截，余下部分再接上去就是
/// 一条坏行。窗口这样撑开：慢定时器下 100 条 512 KiB 的行先全部入队，`flush` 把它们逐块写出、文件
/// 逐块增长；第一块落地后调用 `create_transcripts`，它不得先于这次 flush 完成。
#[tokio::test]
async fn create_transcripts_waits_for_an_in_flight_drain_before_repairing_a_registered_session() {
    const LINES: usize = 100;
    let home = tempdir();
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home.path()),
        Duration::from_secs(3600),
        1024 * 1024,
    ));
    let cwd = entry_cwd(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());

    // 慢定时器：这些条目只入队、不写出，直到下面的 flush。每条 512 KiB 强，一块（上限 1 MiB）只装得下一条，
    // 所以 flush 是 100 次独立的"打开 → 追加 → 关闭"，文件逐块增长。
    let padding = "x".repeat(512 * 1024);
    let mut pending = Vec::new();
    for n in 0..LINES {
        let store = Arc::clone(&store);
        let session = session.clone();
        let cwd = cwd.clone();
        let padding = padding.clone();
        pending.push(tokio::spawn(async move {
            store
                .append_entry(
                    &session,
                    input_value(&user_input(&cwd, Some(&format!("u-{n:03}")), &padding)),
                    None,
                    None,
                )
                .await
        }));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        fs::metadata(&file).unwrap().len(),
        0,
        "前提：全部条目都已入队、尚未写出"
    );

    let flushing = {
        let store = Arc::clone(&store);
        let session = session.clone();
        tokio::spawn(async move {
            store.flush(&session).await.unwrap();
            std::time::Instant::now()
        })
    };
    // 让出到第一块落地为止（不睡眠：Windows 定时器粒度约 15 ms，一次 sleep 就可能错过整个窗口）：
    // 此刻 flush 正持着单写者锁，后面还有近百块要写。
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while fs::metadata(&file).map_or(0, |metadata| metadata.len()) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the flush never started writing"
        );
        tokio::task::yield_now().await;
    }
    let create = async {
        store
            .create_transcripts(&session, working_dir(), None)
            .await
            .unwrap();
        std::time::Instant::now()
    };
    let (create_at, flush_at) = tokio::join!(create, flushing);
    let flush_at = flush_at.unwrap();
    assert!(
        create_at >= flush_at,
        "create_transcripts must wait for the in-flight drain; it finished {:?} before the flush did",
        flush_at.duration_since(create_at)
    );
    for receipt in pending {
        receipt.await.unwrap().unwrap();
    }
    // 修复发生在写完之后：100 行一条不少、全部完整。
    assert_eq!(lines(&file).len(), LINES);
}
/// 并发冒烟（R38）。评审要求的是 `#[tokio::test(flavor = "multi_thread", worker_threads = 4)]`，但本 crate
/// 的 tokio 没有 `rt-multi-thread` 特性（本轮不改清单），作为等价物：4 个操作系统线程各跑一个
/// current-thread 运行时，共享同一个 `Arc<JsonlStore>` 并发追加——修订赋值的 std 锁、写队列的队列锁与
/// drain 锁、跨运行时的回执都真正跨线程——主线程同时 flush 兜底，最后终读、核对盘上顺序并删除。
#[test]
fn concurrent_appends_from_four_threads_land_each_entry_once_in_revision_order() {
    const THREADS: usize = 4;
    const PER_THREAD: usize = 50;
    const TOTAL: usize = THREADS * PER_THREAD;

    let home = tempdir();
    let store = Arc::new(store(home.path()));
    let cwd = entry_cwd(home.path());
    let session = sid();
    let file = session_file(home.path(), working_dir(), session.as_str());
    let main = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    main.block_on(store.create_transcripts(&session, working_dir(), None))
        .unwrap();

    let (done, results) = std::sync::mpsc::channel();
    let workers: Vec<_> = (0..THREADS)
        .map(|thread| {
            let store = Arc::clone(&store);
            let session = session.clone();
            let cwd = cwd.clone();
            let done = done.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                let receipts = runtime.block_on(async {
                    let mut receipts = Vec::with_capacity(PER_THREAD);
                    for index in 0..PER_THREAD {
                        let n = thread * PER_THREAD + index;
                        let entry = input_value(&user_input(&cwd, Some(&format!("u-{n:04}")), "m"));
                        receipts.push(
                            store
                                .append_entry(&session, entry, None, None)
                                .await
                                .map_err(|error| format!("{error:?}"))?,
                        );
                    }
                    Ok::<Vec<AppendReceipt>, String>(receipts)
                });
                let _ = done.send(receipts);
            })
        })
        .collect();

    // 主线程持续 flush 兜底：先退出的工作线程的运行时会带走它武装的定时器，其余线程排队中的行由这里排空。
    main.block_on(async {
        let mut settled = Vec::new();
        let drain_all = async {
            while settled.len() < THREADS {
                store.flush(&session).await.unwrap();
                settled.extend(results.try_iter());
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), drain_all)
            .await
            .expect("every concurrent append must settle within 60 s");
        for receipts in &settled {
            receipts
                .as_ref()
                .expect("every concurrent append must succeed");
        }
        let mut receipts: Vec<AppendReceipt> = settled
            .into_iter()
            .flat_map(|receipts| receipts.unwrap())
            .collect();
        receipts.sort_by_key(|receipt| receipt.revision);
        assert_eq!(
            receipts
                .iter()
                .map(|receipt| receipt.revision)
                .collect::<Vec<_>>(),
            (0..TOTAL as u64).collect::<Vec<_>>(),
            "every revision 0..N is assigned exactly once"
        );

        store.flush(&session).await.unwrap();
        let records = read(&store, &session_target(&session), &ReadParams::default()).await;
        assert_eq!(records.len(), TOTAL, "all N entries are present");
        assert_eq!(
            revisions(&records),
            (0..TOTAL as u64).collect::<Vec<_>>(),
            "revisions 0..N in order"
        );
        let unique: std::collections::HashSet<&str> = uuids(&records).into_iter().collect();
        assert_eq!(unique.len(), TOTAL, "no duplicate entry");
        // 盘上第 i 行就是拿到修订 i 的那条：行序 = 修订序。
        let on_disk = lines(&file);
        assert_eq!(on_disk.len(), TOTAL);
        for (line, receipt) in on_disk.iter().zip(&receipts) {
            assert_eq!(line["uuid"], receipt.uuid.as_str());
        }

        let report = store.delete_transcript(&session, true).await.unwrap();
        assert_eq!(report.file_removed, Some(true));
        assert!(!file.exists(), "the transcript file is gone");
    });
    for worker in workers {
        worker.join().expect("worker thread must not panic");
    }
}

/// A7：删除与首次子代理追加赛跑时不得留下幽灵文件。追加在同步段复查到删除栅栏时，本次调用刚建出来的
/// 子代理文件要一并移除——删除方可能在它建出来之前就已经扫过会话目录，之后再没有人清理它。
/// 这是竞态：两个操作系统线程对齐起跑（追加线程 vs 删除线程），重复 1000 轮，每轮结束后会话目录
/// 不得存在。修复后任何交错都不留文件；修复前"删除先扫过目录、追加随后才建出文件"的轮次会留下
/// `subagents/agent-a1.v2.jsonl`（本机实测约每轮 1%，1000 轮足以稳定复现）。
#[test]
fn a_delete_racing_the_first_agent_append_leaves_no_ghost_agent_file() {
    const ROUNDS: usize = 1000;
    let home = tempdir();
    let store = Arc::new(store(home.path()));
    let cwd = entry_cwd(home.path());
    let main = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let mut ghosts: Vec<(usize, Vec<PathBuf>)> = Vec::new();
    for round in 0..ROUNDS {
        let session = sid();
        main.block_on(store.create_transcripts(&session, working_dir(), None))
            .unwrap();
        let dir = session_dir(home.path(), working_dir(), session.as_str());
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let appending = {
            let store = Arc::clone(&store);
            let session = session.clone();
            let cwd = cwd.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                barrier.wait();
                runtime.block_on(store.append_entry(
                    &session,
                    input_value(&sidechain_input(&cwd, Some("s-1"), 0, "a1", "side")),
                    None,
                    None,
                ))
            })
        };
        barrier.wait();
        main.block_on(store.delete_transcript(&session, true))
            .unwrap();
        // Ok：赶在删除之前写完；Err(DeleteFenced)：被栅栏拦下。两者之外的结局都是缺陷。
        let outcome = appending.join().expect("appending thread must not panic");
        assert!(
            matches!(outcome, Ok(_) | Err(TranscriptError::DeleteFenced { .. })),
            "the racing append must either land before the delete or be fenced, got {outcome:?}"
        );
        if dir.exists() {
            ghosts.push((round, collect_paths(&dir)));
            let _ = fs::remove_dir_all(&dir);
        }
    }
    assert!(
        ghosts.is_empty(),
        "{} of {ROUNDS} rounds left a ghost agent file behind, e.g. {:?}",
        ghosts.len(),
        ghosts.first()
    );
}

// ---- 子代理会话的落点与定位 ----

/// 子代理会话的主转录落在**父会话目录**的 `subagents/agent-{子会话}.v2.jsonl`，
/// 父会话主文件里看不到它的消息。
#[tokio::test]
async fn subagent_session_transcript_lives_under_the_parent_directory() {
    let home = tempdir();
    let store = store(home.path());
    let cwd = entry_cwd(home.path());
    let parent = sid();
    let child = sid();
    store
        .create_transcripts(&parent, working_dir(), None)
        .await
        .unwrap();
    store
        .create_transcripts(&child, working_dir(), Some(parent.clone()))
        .await
        .unwrap();

    let child_file = agent_file(home.path(), working_dir(), parent.as_str(), child.as_str());
    assert!(
        child_file.is_file(),
        "子代理会话的转录落在父会话目录的 subagents 下"
    );
    assert!(
        !session_file(home.path(), working_dir(), child.as_str()).exists(),
        "子代理会话不另外建自己的主文件"
    );

    store
        .append_entry(
            &child,
            input_value(&user_input(&cwd, Some("c-1"), "child")),
            None,
            None,
        )
        .await
        .unwrap();
    let parent_lines = lines(&session_file(home.path(), working_dir(), parent.as_str()));
    assert!(
        parent_lines.iter().all(|line| line["uuid"] != "c-1"),
        "子代理消息不进父会话主视图"
    );
    assert_eq!(uuids_of_lines(&lines(&child_file)), ["c-1"]);
}

/// 无父的普通会话保持自己的主文件（不落到任何 `subagents/` 下）。
#[tokio::test]
async fn root_session_transcript_stays_in_the_project_directory() {
    let home = tempdir();
    let store = store(home.path());
    let session = sid();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    let file = session_file(home.path(), working_dir(), session.as_str());
    assert!(file.is_file());
    assert!(
        !session_dir(home.path(), working_dir(), session.as_str())
            .join("subagents")
            .exists(),
        "普通会话不建 subagents 目录"
    );
}

/// 重启后按会话 ID 两级反查：只有 `{parent}/subagents/agent-{child}.v2.jsonl` 时也能恢复。
#[tokio::test]
async fn subagent_session_recovers_from_its_parent_directory() {
    let home = tempdir();
    let cwd = entry_cwd(home.path());
    let parent = sid();
    let child = sid();
    {
        let store = store(home.path());
        store
            .create_transcripts(&parent, working_dir(), None)
            .await
            .unwrap();
        store
            .create_transcripts(&child, working_dir(), Some(parent.clone()))
            .await
            .unwrap();
        store
            .append_entry(
                &child,
                input_value(&user_input(&cwd, Some("c-1"), "child")),
                None,
                None,
            )
            .await
            .unwrap();
    }
    // 新实例：内存登记表为空，只能从盘上按会话 ID 反查。
    let restarted = store(home.path());
    let records = read(&restarted, &session_target(&child), &ReadParams::default()).await;
    assert_eq!(uuids(&records), ["c-1"]);
}

/// 同一 `subagents/` 目录下的兄弟文件不串味：按会话 ID 精确匹配。
#[tokio::test]
async fn subagent_lookup_matches_the_exact_session_id() {
    let home = tempdir();
    let writer = store(home.path());
    let cwd = entry_cwd(home.path());
    let parent = sid();
    let child = sid();
    let grandchild = sid();
    writer
        .create_transcripts(&parent, working_dir(), None)
        .await
        .unwrap();
    for (session, parent_session, uuid) in [(&child, &parent, "c-1"), (&grandchild, &child, "g-1")]
    {
        writer
            .create_transcripts(session, working_dir(), Some(parent_session.clone()))
            .await
            .unwrap();
        writer
            .append_entry(
                session,
                input_value(&user_input(&cwd, Some(uuid), uuid)),
                None,
                None,
            )
            .await
            .unwrap();
    }
    // 清掉内存登记，强制走两级扫描。
    let restarted = store(home.path());
    assert_eq!(
        uuids(&read(&restarted, &session_target(&child), &ReadParams::default()).await),
        ["c-1"]
    );
    assert_eq!(
        uuids(
            &read(
                &restarted,
                &session_target(&grandchild),
                &ReadParams::default()
            )
            .await
        ),
        ["g-1"]
    );
}

/// `list_session_ids` 从两级目录枚举子代理会话。
#[tokio::test]
async fn list_session_ids_includes_subagent_sessions() {
    let home = tempdir();
    let store = store(home.path());
    let parent = sid();
    let child = sid();
    store
        .create_transcripts(&parent, working_dir(), None)
        .await
        .unwrap();
    store
        .create_transcripts(&child, working_dir(), Some(parent.clone()))
        .await
        .unwrap();
    let ids: Vec<String> = store
        .list_session_ids()
        .await
        .unwrap()
        .into_iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    assert!(ids.contains(&parent.as_str().to_owned()));
    assert!(ids.contains(&child.as_str().to_owned()));
}

/// 删除子代理会话：文件与自己的会话目录一起消失，父会话主文件保留。
#[tokio::test]
async fn deleting_a_subagent_session_removes_its_file_and_directory() {
    let home = tempdir();
    let store = store(home.path());
    let parent = sid();
    let child = sid();
    store
        .create_transcripts(&parent, working_dir(), None)
        .await
        .unwrap();
    store
        .create_transcripts(&child, working_dir(), Some(parent.clone()))
        .await
        .unwrap();
    let child_file = agent_file(home.path(), working_dir(), parent.as_str(), child.as_str());
    assert!(child_file.is_file());
    store.delete_transcript(&child, true).await.unwrap();
    assert!(!child_file.exists(), "子代理转录被删除");
    assert!(
        !session_dir(home.path(), working_dir(), child.as_str()).exists(),
        "自己的会话目录也一并移除"
    );
    assert!(
        session_file(home.path(), working_dir(), parent.as_str()).is_file(),
        "父会话主文件保留"
    );
}

/// 删除父会话：`subagents/` 下的子代理转录随会话目录一起消失。
#[tokio::test]
async fn deleting_the_parent_removes_its_subagent_transcripts() {
    let home = tempdir();
    let store = store(home.path());
    let parent = sid();
    let child = sid();
    store
        .create_transcripts(&parent, working_dir(), None)
        .await
        .unwrap();
    store
        .create_transcripts(&child, working_dir(), Some(parent.clone()))
        .await
        .unwrap();
    let child_file = agent_file(home.path(), working_dir(), parent.as_str(), child.as_str());
    assert!(child_file.is_file());
    store.delete_transcript(&parent, true).await.unwrap();
    assert!(!child_file.exists(), "父会话删除带走子代理转录");
    assert!(!session_dir(home.path(), working_dir(), parent.as_str()).exists());
}

/// `get_transcript_path` 端到端（契约层 + JSONL 后端）：待落盘时给出将要落盘的路径且不建文件，
/// 首次写入后文件正好落在同一个路径上。
#[tokio::test]
async fn transcript_path_points_at_the_file_before_and_after_it_lands() {
    use codeagent_plugin_session_management::codeagent::transcript::Transcript;
    use codeagent_plugin_session_management::codeagent::transcript_jsonl::SharedJsonlStore;
    use context_management_contracts::transcript::SessionInitEntryInputExt;
    use context_management_contracts::transcript::transcript::{
        ChainEntryInput, SessionInitEntryInput, TranscriptApi,
    };

    let home = tempdir();
    let store = Arc::new(store(home.path()));
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(SharedJsonlStore::new(Arc::clone(&store))))
        .unwrap();
    let session = sid();
    transcript.pending_inits().defer(
        &session,
        working_dir().to_path_buf(),
        None,
        EntryInput::SessionInit(SessionInitEntryInput::new(
            ChainEntryInput {
                uuid: None,
                timestamp: "2026-12-01T12:00:00.000Z".to_owned(),
                is_sidechain: false,
                cwd: entry_cwd(home.path()),
                user_type: "external".to_owned(),
                version: "1".to_owned(),
            },
            Some("default".to_owned()),
            None,
            None,
            None,
        )),
    );
    let expected = session_file(home.path(), working_dir(), session.as_str());

    let before = transcript.get_transcript_path(&session).await.unwrap();
    assert_eq!(before, Some(expected.clone()));
    assert!(!expected.exists(), "locating must not create the file");

    transcript
        .append_entry(&session, user_input(".", None, "hello"), None, None)
        .await
        .unwrap();
    assert_eq!(
        transcript.get_transcript_path(&session).await.unwrap(),
        Some(expected.clone())
    );
    assert!(expected.is_file());
    // 从未登记、盘上也没有的会话：没有文件，不是错误。
    assert_eq!(transcript.get_transcript_path(&sid()).await.unwrap(), None);
}
