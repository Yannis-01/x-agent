//! 会话消息格式的黑盒验证：挂真实的插件栈（transcript + JSONL 后端 + session + context +
//! context-attachments，端到端用例再加 agent-runtime），数据落在真实的 JSONL 文件里，只经
//! 公开的服务、HTTP 端点和磁盘文件驱动与断言。会话、转录与上下文都不用替身。
//!
//! 每个用例都经过一次「重启」：卸载全部插件后，在同一份配置根目录上重新挂载，只凭磁盘
//! 恢复。与 `session_attachment_blackbox` 的区别：那里直接装配 `Session`，只覆盖附件条目；
//! 这里覆盖每一种消息，以及分叉、回退、压缩、导出、消息端点和重启后的模型请求。

use crate::support;

use support::real_process::{
    Process, append, boot, boot_with_settings, create_session, first_request_labels, labels, mount,
    run_turn,
};

use context_management_contracts::session::MessageExt;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::unpack;
use codeagent_plugin_session_management::codeagent::session::config::sanitize_path;
use codeagent_plugin_session_management::plugin::codeagent::session_fork::SessionForkPlugin;
use context_management_contracts::EventEnvelope;
use context_management_contracts::context::RequestContext;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPhase, AttachmentSerializeService,
};
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::context::service::context_attachments::{
    AttachmentCollectEvent, ContextAttachmentsService,
};
use context_management_contracts::session::AttachmentMessageExt;
use context_management_contracts::session::service::SessionCreatedEvent;
use context_management_contracts::session::session::{
    ForkMode, ForkOptions, MessageAnchor, MessageRange,
};
use context_management_contracts::session::{
    AttachmentMessage, Message, MessageBlock, MessageId, SessionCreatedPayload, SessionError,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{QuerySource, ToolCallId};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{CallbackError, Listener, ListenerOptions, PluginRunContext};
use core_contracts::SessionId;
use http_body_util::BodyExt;
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use serde_json::{Value, json};
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 会话插件在 v1 与 v2 各注册 4 个端点。
const SESSION_ROUTES: usize = 4 * 2;

/// 测试收集器使用的提供方类型。
const NOTE_SUBTYPE: &str = "note";

const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{sessionID}/message");

/// 当前视图里每条消息的简写。
async fn describe_live(process: &Process, session_id: &SessionId) -> Vec<String> {
    describe(
        &process
            .sessions()
            .api
            .get_session_messages(session_id, None)
            .expect("the session has a message view")
            .messages,
    )
}

/// 重启后打开会话，返回视图里每条消息的简写。
async fn describe_restored(process: &Process, session_id: &SessionId) -> Vec<String> {
    process
        .sessions()
        .api
        .open_session(session_id, None, None)
        .await
        .expect("the session is restored from disk");
    describe_live(process, session_id).await
}

/// 把 JSON 值的按键名排序。
///
/// 落盘的行按固定键序写出，读回的对象键序有序；内存里按插入顺序构造的对象在比较前先排成
/// 同一种形状，简写才不受构建里是否启用 `preserve_order` 的影响。
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let keys = map.keys().cloned().collect::<BTreeSet<_>>();
            Value::Object(
                keys.into_iter()
                    .map(|key| {
                        let value = canonical(&map[&key]);
                        (key, value)
                    })
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        _ => value.clone(),
    }
}

/// 会话运行期注入的日期提醒（`date_change` 附件）。
///
/// 本文件的用例关注消息种类、顺序与标识，统一把它从视图、条目与请求简写里滤掉；日期注入本身
/// 由 `session_attachment_blackbox`、`codeagent_context_attachments` 与 bootstrap 黑盒覆盖。
const INJECTED_DATE_SUBTYPE: &str = "date_change";

/// 一条消息是否为注入的日期提醒。
fn is_injected_date(message: &Message) -> bool {
    message
        .provider()
        .is_some_and(|body| body.subtype == INJECTED_DATE_SUBTYPE)
}

/// 请求简写里去掉注入的日期提醒（正文随当天变化）。
fn without_injected_date(labels: Vec<String>) -> Vec<String> {
    labels
        .into_iter()
        .filter(|label| !label.contains("Today's date is"))
        .collect()
}

/// 磁盘条目里去掉注入的日期提醒条目。
fn entries_without_injected_date(entries: Vec<Value>) -> Vec<Value> {
    entries
        .into_iter()
        // 日期提醒是附件条目：提供方类型在顶层（旧形态）或内层 `message.type`（新形态）。
        .filter(|entry| {
            entry["subtype"] != INJECTED_DATE_SUBTYPE
                && entry["message"]["type"] != INJECTED_DATE_SUBTYPE
        })
        .collect()
}

/// 视图里每条消息的简写：会话消息写「类别[来源细分]:消息标识:内容块」，附件与扩展写
/// 「类别/提供方类型:元数据」，边界只写类别；注入的日期提醒不计入。
fn describe(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| !is_injected_date(message))
        .map(|message| {
            let kind = match message {
                Message::System(_) => "system",
                Message::User(_) => "user",
                Message::Assistant(_) => "assistant",
                Message::Tool(_) => "tool",
                Message::Attachment(body) => {
                    return format!("attachment/{}:{}", body.subtype, canonical(&body.content));
                }
                Message::Extension(body) => {
                    return format!("extension/{}:{}", body.subtype, canonical(&body.content));
                }
                Message::CompactBoundary(_) => return "compact_boundary".to_owned(),
                Message::RevertBoundary(_) => return "revert_boundary".to_owned(),
            };
            let subtype = message
                .conversation()
                .and_then(|body| body.subtype.as_deref())
                .map_or(String::new(), |subtype| format!("[{subtype}]"));
            format!(
                "{kind}{subtype}:{}:{:?}",
                message.head().id.0,
                message.blocks()
            )
        })
        .collect()
}

/// 会话文件：`{config_home}/projects/{sanitize(cwd)}/{session_id}.v2.jsonl`。
fn session_file(home: &Path, cwd: &Path, session: &SessionId) -> PathBuf {
    home.join("projects")
        .join(sanitize_path(&support::stored_cwd(cwd)))
        .join(format!("{session}.v2.jsonl"))
}

/// 磁盘上的全部条目行（已剥离 v2 版本头）。
fn disk_entries(path: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).expect("the session file exists");
    let mut lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("every line is JSON"))
        .collect();
    if lines.first().is_some_and(|line| line["type"] == "format") {
        lines.remove(0);
    }
    lines
}

/// 按消息标识找磁盘上的会话消息条目。
fn entry<'a>(entries: &'a [Value], id: &str) -> &'a Value {
    entries
        .iter()
        .find(|entry| entry["message"]["id"] == id)
        .unwrap_or_else(|| panic!("message {id} is on disk: {entries:?}"))
}

/// 磁盘上指定提供方类型的附件条目的内层 `message`（提供方类型就是它的 `type`）。
fn attachments<'a>(entries: &'a [Value], subtype: &str) -> Vec<&'a Value> {
    entries
        .iter()
        .filter(|entry| entry["type"] == "attachment" && entry["message"]["type"] == subtype)
        .map(|entry| &entry["message"])
        .collect()
}

/// 一条来源细分为 `hook_result` 的用户消息。
fn hook_result(id: &str, text: &str) -> Message {
    let mut message = support::user_message(id, text);
    message
        .conversation_mut()
        .expect("a user message has a conversation body")
        .subtype = Some("hook_result".into());
    message
}

/// 一段覆盖全部消息类别的对话：文本、工具调用与结果、命令、钩子结果、扩展、字符串附件、
/// 结构化附件，以及一条带扩展元数据的消息。
fn conversation() -> Vec<Message> {
    let mut summary = support::user_message("msg-9", "总结一下");
    summary
        .head_mut()
        .meta
        .insert("agentName".into(), json!("reviewer"));
    summary
        .head_mut()
        .meta
        .insert("isCompactSummary".into(), json!(true));
    let mut prompt = support::user_message("msg-1", "帮我看看这个文件");
    prompt
        .conversation_mut()
        .expect("a user message has a conversation body")
        .head
        .meta
        .insert("isUserPrompt".into(), json!(true));
    vec![
        prompt,
        support::message(
            "msg-2",
            Message::Assistant,
            vec![
                MessageBlock::Text {
                    text: "我来读".into(),
                },
                MessageBlock::ToolUse {
                    id: ToolCallId::new("a"),
                    name: "read".into(),
                    input: json!({"path": "a.txt"}),
                },
            ],
        ),
        support::message(
            "msg-3",
            Message::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: ToolCallId::new("a"),
                content: json!("文件内容"),
                is_error: false,
            }],
        ),
        support::command_message(
            "msg-4",
            vec![MessageBlock::Text {
                text: "/clear".into(),
            }],
        ),
        hook_result("msg-5", "<system-reminder>已保存</system-reminder>"),
        Message::Extension(AttachmentMessage::new(
            "memory",
            json!({"note": "记住这一点"}),
        )),
        support::text_attachment("steer", "先看这个"),
        support::attachment_message("file", json!({"path": "a.txt", "name": "a.txt"})),
        summary,
    ]
}

/// 这段对话在视图里的简写。
fn described_conversation() -> Vec<String> {
    describe(&conversation())
}

/// 会话创建在返回前把日期附件写进会话：调用方拿到会话时它已经在视图里，因此随后首轮的
/// 「先读修订、再以该修订追加」不会再与创建期写入抢修订。
#[tokio::test]
async fn session_creation_writes_the_date_attachment_before_returning() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;

    let messages = first
        .sessions()
        .api
        .get_session_messages(&session_id, None)
        .expect("the session has a message view")
        .messages;
    assert_eq!(
        messages
            .iter()
            .filter(|message| is_injected_date(message))
            .count(),
        1,
        "create 返回前日期附件已落盘：{messages:?}"
    );
    first.shutdown().await;
}

/// 创建要等 `session-management/session/created` 的订阅方：订阅方在创建返回前写入的会话消息，调用方拿到会话时
/// 已经能看到；不等它们，首轮"读修订再追加"就会与这些创建期写入并发。
#[tokio::test]
async fn session_creation_waits_for_created_subscribers() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let mut first = boot(home.path(), None).await;
    let sessions = first.sessions();
    mount(
        &mut first,
        FunctionPlugin::new(
            "test.slow-created-subscriber",
            move |run: PluginRunContext, _: Arc<()>| {
                let sessions = Arc::clone(&sessions);
                run.on(Listener::<SessionCreatedEvent>::observer({
                    let sessions = Arc::clone(&sessions);
                    move |_, envelope: EventEnvelope<SessionCreatedPayload>| {
                        let (session_id, _) = unpack(envelope);
                        let sessions = Arc::clone(&sessions);
                        async move {
                            tokio::time::sleep(Duration::from_millis(80)).await;
                            sessions
                                .api
                                .append_message(
                                    &session_id,
                                    support::user_message("late-created", "late"),
                                    None,
                                )
                                .await
                                .expect("the subscriber writes after the delay");
                            Ok(())
                        }
                    }
                })
                .options(ListenerOptions::global()))
                    .expect("the listener registers");
                async { Ok::<_, Infallible>(()) }
            },
        ),
        (),
    )
    .await;

    create_session(&first, &session_id, &workspace).await;

    // create 返回后订阅方的写入已完成：它等待了这个 80ms 的订阅方。
    let ids = ids_of(&first, &session_id).await;
    assert!(
        ids.iter().any(|id| id == "user:late-created"),
        "创建等待订阅方完成：{ids:?}"
    );
    first.shutdown().await;
}

#[tokio::test]
async fn every_message_kind_keeps_its_shape_on_disk_and_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    for message in conversation() {
        append(&first, &session_id, message).await;
    }
    let live = describe_live(&first, &session_id).await;
    first.shutdown().await;

    // 磁盘形态：init 记录排第一；每类消息有自己的 `type`；内容块带 `type`；来源细分、
    // 提供方类型与元数据写在条目顶层；附件与扩展没有 `message` 信封；旧格式的字段不再出现。
    let file = session_file(home.path(), &workspace, &session_id);
    let raw = fs::read_to_string(&file).expect("the session file exists");
    for line in raw.lines() {
        let value: Value = serde_json::from_str(line).expect("each line is JSON");
        for legacy in ["role", "kind", "partType"] {
            assert!(
                value.get(legacy).is_none(),
                "no entry carries the legacy top-level field {legacy}: {line}"
            );
        }
        assert!(
            !line.contains("\"part_type\""),
            "content blocks are discriminated by `type`: {line}"
        );
    }
    let entries = entries_without_injected_date(disk_entries(&file));
    assert_eq!(entries.len(), 10_usize, "init 加 9 条消息: {entries:?}");
    let init = &entries[0];
    assert_eq!(init["type"], "system");
    assert_eq!(init["subtype"], "init");
    assert!(
        init["cwd"]
            .as_str()
            .is_some_and(|cwd| cwd.ends_with("workspace")),
        "the init entry records the working directory: {init}"
    );
    assert!(init.get("message").is_none(), "{init}");

    let user = entry(&entries, "msg-1");
    assert_eq!(user["type"], "user");
    assert_eq!(user["message"]["role"], "user");
    assert_eq!(user["message"]["content"], "帮我看看这个文件");
    assert_eq!(
        user["isUserPrompt"], true,
        "the submitted prompt is marked: {user}"
    );

    let assistant = entry(&entries, "msg-2");
    assert_eq!(assistant["type"], "assistant");
    assert_eq!(assistant["message"]["role"], "assistant");
    assert_eq!(assistant["message"]["type"], "message");
    assert_eq!(
        assistant["message"]["content"],
        json!([
            { "type": "text", "text": "我来读" },
            { "type": "tool_use", "id": "a", "name": "read", "input": { "path": "a.txt" } }
        ])
    );

    let tool = entry(&entries, "msg-3");
    assert_eq!(
        tool["type"], "user",
        "tool results are user entries: {tool}"
    );
    assert!(tool.get("isUserPrompt").is_none(), "{tool}");
    assert_eq!(
        tool["message"]["content"],
        json!([{
            "type": "tool_result",
            "tool_use_id": "a",
            "content": "文件内容"
        }])
    );

    assert_eq!(entry(&entries, "msg-4")["subtype"], "command");
    assert!(entry(&entries, "msg-4").get("isUserPrompt").is_none());
    assert_eq!(entry(&entries, "msg-5")["subtype"], "hook_result");
    assert!(entry(&entries, "msg-5").get("isUserPrompt").is_none());

    let summary = entry(&entries, "msg-9");
    assert_eq!(summary["agentName"], "reviewer");
    assert_eq!(
        summary["isCompactSummary"], true,
        "message metadata wins over the empty entry flag: {summary}"
    );

    let extension = entries
        .iter()
        .find(|entry| entry["type"] == "extension")
        .expect("the extension message is on disk");
    assert_eq!(extension["message"]["type"], "memory");
    assert_eq!(
        extension["message"]["content"],
        json!({ "note": "记住这一点" })
    );
    assert!(extension.get("subtype").is_none(), "{extension}");

    let steers = attachments(&entries, "steer");
    assert_eq!(steers.len(), 1_usize, "{entries:?}");
    assert_eq!(steers[0]["content"], "先看这个");

    let files = attachments(&entries, "file");
    assert_eq!(files.len(), 1_usize, "{entries:?}");
    assert_eq!(
        files[0]["content"],
        json!({ "path": "a.txt", "name": "a.txt" })
    );

    // 重启：只凭磁盘恢复，每一类消息的类别、来源细分、消息标识与内容都与重启前一致。
    let second = boot(home.path(), None).await;
    assert_eq!(
        describe_restored(&second, &session_id).await,
        live,
        "the restarted process reads back the same messages"
    );
    assert_eq!(live, described_conversation());
    second.shutdown().await;
}

#[tokio::test]
async fn a_fork_carries_every_message_kind_and_survives_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    for message in conversation() {
        append(&first, &session_id, message).await;
    }
    let fork = first
        .sessions()
        .api
        .fork_session(
            &session_id,
            ForkOptions {
                mode: ForkMode::Clone,
                ..ForkOptions::default()
            },
        )
        .await
        .expect("the session is forked");
    let child = fork.session_id;
    assert_eq!(
        describe_live(&first, &child).await,
        described_conversation(),
        "the fork starts with every message of its parent"
    );
    first.shutdown().await;

    let second = boot(home.path(), None).await;
    assert_eq!(
        describe_restored(&second, &child).await,
        described_conversation(),
        "the forked session survives the restart"
    );
    assert_eq!(
        describe_restored(&second, &session_id).await,
        described_conversation(),
        "forking leaves the parent intact"
    );
    second.shutdown().await;
}

#[tokio::test]
async fn a_rewind_before_a_restart_stays_rewound_after_it() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    for id in ["a", "b", "c"] {
        append(&first, &session_id, support::user_message(id, id)).await;
    }
    first
        .sessions()
        .api
        .rewind_message(&session_id, MessageId("c".into()), None)
        .await
        .expect("the session is rewound");
    first.shutdown().await;

    // 盘上内容条目原样保留，末尾多一条回退操作。
    let entries = entries_without_injected_date(disk_entries(&session_file(
        home.path(),
        &workspace,
        &session_id,
    )));
    assert_eq!(entries.len(), 5_usize, "{entries:?}");
    assert_eq!(entries[4]["subtype"], "rewind");

    let second = boot(home.path(), None).await;
    assert_eq!(
        describe_restored(&second, &session_id).await,
        describe(&[
            support::user_message("a", "a"),
            support::user_message("b", "b")
        ]),
        "the restarted session keeps the rewind"
    );
    second.shutdown().await;
}

#[tokio::test]
async fn a_compacted_session_reads_boundary_then_summary_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    for (id, text) in [("m1", "first"), ("m2", "second")] {
        append(&first, &session_id, support::user_message(id, text)).await;
    }
    // 压缩把「压缩前两条」换成「压缩边界 + 摘要」。
    first
        .sessions()
        .api
        .replace_message(
            &session_id,
            MessageRange {
                start: MessageId("m1".into()),
                end: MessageId("m2".into()),
            },
            vec![
                support::compact_boundary("cb1"),
                support::user_message("summary", "summary text"),
            ],
            None,
        )
        .await
        .expect("the compacted range is replaced");
    first.shutdown().await;

    // 盘上是一条压缩操作；压缩边界是 `type=system`、`subtype=compact_boundary` 的条目。
    let file = session_file(home.path(), &workspace, &session_id);
    let entries = entries_without_injected_date(disk_entries(&file));
    assert_eq!(entries.len(), 4_usize, "{entries:?}");
    assert_eq!(entries[3]["subtype"], "compact");
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains(r#""subtype":"compact_boundary""#)
    );

    // 恢复出的是模型视图：压缩照常执行消息替换，压缩前的两条不在视图里，边界后面跟着摘要。
    // 「展示是否包含压缩前消息」只管 /message 的展示读取，不经由恢复路径。
    let second = boot(home.path(), None).await;
    let mut expected = vec!["compact_boundary".to_owned()];
    expected.extend(describe(&[support::user_message(
        "summary",
        "summary text",
    )]));
    assert_eq!(
        describe_restored(&second, &session_id).await,
        expected,
        "the restarted session keeps the compaction"
    );
    second.shutdown().await;
}

/// 把 `range` 内的当前消息换成「压缩边界 + 摘要」，与压缩提交写进会话的形态一致。
async fn compact(
    process: &Process,
    session_id: &SessionId,
    range: (&str, &str),
    boundary: &str,
    summary: (&str, &str),
) {
    process
        .sessions()
        .api
        .replace_message(
            session_id,
            MessageRange {
                start: MessageId(range.0.into()),
                end: MessageId(range.1.into()),
            },
            vec![
                support::compact_boundary(boundary),
                support::user_message(summary.0, summary.1),
            ],
            None,
        )
        .await
        .expect("the compacted range is replaced");
}

/// 连做三次压缩：每次压缩都覆盖上一次的边界、摘要与之后的新消息，最后再追加一条。
async fn seed_three_compactions(process: &Process, session_id: &SessionId) {
    append(process, session_id, support::user_message("m1", "第一句")).await;
    append(
        process,
        session_id,
        support::assistant_message("m2", "第一答"),
    )
    .await;
    compact(process, session_id, ("m1", "m2"), "cb1", ("s1", "摘要一")).await;
    append(process, session_id, support::user_message("m3", "第二句")).await;
    compact(process, session_id, ("cb1", "m3"), "cb2", ("s2", "摘要二")).await;
    append(process, session_id, support::user_message("m4", "第三句")).await;
    compact(process, session_id, ("cb2", "m4"), "cb3", ("s3", "摘要三")).await;
    append(process, session_id, support::user_message("m5", "第四句")).await;
}

/// 当前视图里每条消息的标识（模型视图）。
fn view_ids(process: &Process, session_id: &SessionId) -> Vec<String> {
    process
        .sessions()
        .api
        .get_session_messages(session_id, None)
        .expect("the session has a message view")
        .messages
        .iter()
        .filter(|message| !is_injected_date(message))
        .map(|message| message.head().id.0.clone())
        .collect()
}

/// 消息端点返回的 `info.id` 序列。
fn endpoint_ids(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("the message endpoint returns a data array: {body}"))
        .iter()
        .filter_map(|message| message["info"]["id"].as_str().map(str::to_owned))
        .collect()
}

/// 三次压缩后：展示端点给全量消息（压缩前的消息与每次压缩的摘要），模型视图与模型请求
/// 只含最后一次压缩之后的列表；展示读取不重写转录，重启后两者都不变。
#[tokio::test]
async fn several_compactions_keep_the_message_endpoint_complete_while_the_model_sees_the_compacted_list()
 {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let routes = support::http::RecordedRoutes::default();

    let first = boot(home.path(), Some(routes.clone())).await;
    create_session(&first, &session_id, &workspace).await;
    seed_three_compactions(&first, &session_id).await;

    // 模型视图：压缩照常执行替换，只剩最后一次压缩的摘要与它之后的消息。
    assert_eq!(view_ids(&first, &session_id), ["cb3", "s3", "m5"]);

    // 展示视角：压缩不执行替换，压缩前的消息全在，三次压缩的摘要各就各位。
    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        endpoint_ids(&body),
        ["m1", "m2", "s1", "m3", "s2", "m4", "s3", "m5"],
        "message endpoint lists every message: {body}"
    );
    assert!(
        body["data"]
            .as_array()
            .is_some_and(|data| data.iter().all(|message| message["info"]["id"] != "cb3")),
        "compact boundaries are markers, not messages: {body}"
    );

    let file = session_file(home.path(), &workspace, &session_id);
    let transcript = first
        .root
        .service_snapshot::<TranscriptService>()
        .expect("the transcript plugin publishes its service");
    transcript
        .api
        .flush(&session_id)
        .await
        .expect("the transcript is flushed before the disk snapshot");
    let before = fs::read(&file).unwrap();
    let _ = list_messages(&routes, &session_id).await;
    assert_eq!(
        fs::read(&file).unwrap(),
        before,
        "listing messages reads the transcript and never rewrites it"
    );
    assert_eq!(
        disk_entries(&file)
            .iter()
            .filter(|entry| entry["subtype"] == "compact")
            .count(),
        3_usize,
        "every compaction stays one op on disk"
    );
    first.shutdown().await;

    // 重启后：模型视图仍是压缩后的列表，展示端点仍是全量。
    let second = boot(home.path(), Some(routes.clone())).await;
    second
        .sessions()
        .api
        .open_session(&session_id, None, None)
        .await
        .expect("the session is restored from disk");
    assert_eq!(view_ids(&second, &session_id), ["cb3", "s3", "m5"]);
    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        endpoint_ids(&body),
        ["m1", "m2", "s1", "m3", "s2", "m4", "s3", "m5"],
        "the endpoint keeps every message after a restart: {body}"
    );

    // 模型请求同样只含压缩后的列表：压缩前的消息不进上下文。
    let context = second
        .root
        .service_snapshot::<ContextService>()
        .expect("the context plugin publishes its service");
    // 会话上下文可能已经随恢复建好（`SessionAlreadyExists` 就是这个意思）；缺的那一步由下面
    // 的组装请求自己暴露。
    let _ = context.api.create_session_context(&session_id).await;
    let assembled = request(&context, &session_id).await;
    assert_eq!(
        without_injected_date(labels(&assembled.messages)),
        ["user:摘要三", "user:第四句"],
        "the model only sees the compacted list"
    );
    second.shutdown().await;
}

/// 同一个场景下把 `showPreCompactMessages` 关掉：展示端点直接给压缩后的列表，与模型视图一致。
#[tokio::test]
async fn the_message_endpoint_returns_the_compacted_list_when_pre_compact_messages_are_hidden() {
    const HIDE_PRE_COMPACT: &str = r#"{"showPreCompactMessages": false}"#;
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let routes = support::http::RecordedRoutes::default();

    let first = boot_with_settings(home.path(), Some(routes.clone()), Some(HIDE_PRE_COMPACT)).await;
    create_session(&first, &session_id, &workspace).await;
    seed_three_compactions(&first, &session_id).await;

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        endpoint_ids(&body),
        ["s3", "m5"],
        "the endpoint falls back to the model view: {body}"
    );
    first.shutdown().await;

    // 重启后设置照样生效：展示与模型视图都只有最后一次压缩之后的列表。
    let second =
        boot_with_settings(home.path(), Some(routes.clone()), Some(HIDE_PRE_COMPACT)).await;
    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(endpoint_ids(&body), ["s3", "m5"], "{body}");
    assert_eq!(
        describe_restored(&second, &session_id).await,
        describe(&[
            support::compact_boundary("cb3"),
            support::user_message("s3", "摘要三"),
            support::user_message("m5", "第四句"),
        ]),
        "the restored view stays compacted"
    );
    second.shutdown().await;
}

#[tokio::test]
async fn export_after_a_restart_lists_the_conversation_and_the_attachment_references() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    append(
        &first,
        &session_id,
        support::user_message("msg-1", "Export me"),
    )
    .await;
    append(
        &first,
        &session_id,
        support::attachment_message("file", json!({"path": "a.txt", "name": "a.txt"})),
    )
    .await;
    first.shutdown().await;

    let second = boot(home.path(), None).await;
    let sessions = second.sessions();
    sessions
        .api
        .open_session(&session_id, None, None)
        .await
        .expect("the session is restored from disk");
    let exported = sessions
        .api
        .export_session(&session_id, Some("notes.txt"))
        .await
        .expect("the session is exported");
    let text = fs::read_to_string(&exported.file_path).expect("the export file exists");
    assert!(
        text.contains("Export me"),
        "the export carries the conversation: {text}"
    );
    assert!(
        text.contains("## References") && text.contains("a.txt"),
        "the export lists the persisted attachment as a reference: {text}"
    );
    second.shutdown().await;
}

/// `file` 附件的序列化服务：元数据里的 `name` 作为一条用户侧文本发给模型。
struct NameSerializer;

impl AttachmentSerializeService for NameSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        attachment.content["name"]
            .as_str()
            .map(|name| AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(format!("[file] {name}")),
            })
            .ok_or_else(|| {
                SessionError::InvalidInput(
                    "the file attachment has no name in its content".to_owned(),
                )
            })
    }
}

/// `steer` 附件的序列化服务，与运行时登记的一致：正文作为一条用户侧文本发给模型。
struct SteerSerializer;

impl AttachmentSerializeService for SteerSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        text_message(attachment)
    }
}

/// 字符串正文作为一条用户侧文本；不是字符串时转换失败。
fn text_message(attachment: &AttachmentMessage) -> Result<AdapterMessage, SessionError> {
    attachment
        .content
        .as_str()
        .map(|text| AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
        .ok_or_else(|| {
            SessionError::InvalidInput(format!(
                "attachment subtype {:?} has no text content",
                attachment.subtype
            ))
        })
}

/// 为 `subtype` 登记一个序列化服务；登记失败时测试直接失败。
fn register_serializer(
    process: &Process,
    subtype: &'static str,
    service: Box<dyn AttachmentSerializeService>,
) {
    process
        .root
        .service_snapshot::<ContextAttachmentsService>()
        .expect("the context plugin publishes the attachments service")
        .api
        .register_attachment_serialize_service(subtype, service)
        .expect("the provider type was not registered before");
}

/// 向消息端点发请求，返回状态码与 JSON 响应体。
async fn list_messages(
    routes: &support::http::RecordedRoutes,
    session_id: &SessionId,
) -> (u16, Value) {
    let router = routes
        .router(MESSAGES.0.clone(), MESSAGES.1)
        .expect("the session plugin registers the message endpoint");
    let request = Request::builder()
        .method(MESSAGES.0)
        .uri(format!("/api/v1/session/{session_id}/message"))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "the message endpoint returns JSON ({error}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

/// 附件在界面上的片段类型随附件消息一起落盘：重启后不需要任何登记，带片段类型的附件直接
/// 出现在消息接口里，没有片段类型的附件不出现在接口里。
#[tokio::test]
async fn the_message_endpoint_shows_a_persisted_attachment_by_its_stored_part_kind() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), Some(support::http::RecordedRoutes::default())).await;
    create_session(&first, &session_id, &workspace).await;
    append(&first, &session_id, support::user_message("msg-1", "hello")).await;
    append(
        &first,
        &session_id,
        support::attachment_message("file", json!({"name": "a.txt"})),
    )
    .await;
    append(
        &first,
        &session_id,
        support::text_attachment("steer", "先看这个"),
    )
    .await;
    first.shutdown().await;

    // 磁盘：片段类型写在附件条目顶层的 `partKind`。
    let file = session_file(home.path(), &workspace, &session_id);
    let entries = disk_entries(&file);
    let steers = attachments(&entries, "steer");
    assert_eq!(steers.len(), 1_usize, "{entries:?}");
    assert_eq!(steers[0]["partKind"], "text", "{}", steers[0]);
    let files = attachments(&entries, "file");
    assert_eq!(files.len(), 1_usize, "{entries:?}");
    assert!(files[0].get("partKind").is_none(), "{}", files[0]);

    let routes = support::http::RecordedRoutes::default();
    let second = boot(home.path(), Some(routes.clone())).await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "the session plugin registers its endpoints"
    );
    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200_u16, "{body}");
    let data = body["data"].as_array().expect("data is an array");
    assert_eq!(data.len(), 2_usize, "{body}");
    assert_eq!(data[0]["info"]["id"], "msg-1", "{body}");
    assert_eq!(data[0]["parts"][0]["text"], "hello", "{body}");
    // 会话服务为追加的消息分配标识：附件消息与它的片段用同一个标识。
    let id = data[1]["info"]["id"]
        .as_str()
        .expect("the attachment has an id");
    assert_eq!(data[1]["info"]["role"], "user", "{body}");
    assert_eq!(
        data[1]["parts"],
        json!([{
            "id": format!("{id}-0"),
            "sessionID": SESSION_ID,
            "messageID": id,
            "type": "text",
            "text": "先看这个",
        }]),
        "{body}"
    );
    second.shutdown().await;
}

/// 重启后的会话组装出的一次模型请求。
async fn request(context: &ContextService, session_id: &SessionId) -> RequestContext {
    context
        .api
        .get_request_context(
            session_id,
            None,
            support::model_ref("test-model"),
            QuerySource("main".into()),
            None,
        )
        .await
        .expect("the request is assembled")
}

#[tokio::test]
async fn the_model_request_after_a_restart_follows_the_stored_messages() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    for message in [
        support::user_message("m1", "hello"),
        support::assistant_message("m2", "hi"),
        support::text_attachment("steer", "先看这个"),
        support::attachment_message("file", json!({"name": "a.txt"})),
        Message::Extension(AttachmentMessage::new(
            "memory",
            json!({"note": "记住这一点"}),
        )),
        hook_result("m3", "<system-reminder>已保存</system-reminder>"),
        support::message(
            "m4",
            Message::Assistant,
            vec![MessageBlock::ToolUse {
                id: ToolCallId::new("a"),
                name: "read".into(),
                input: json!({"path": "a.txt"}),
            }],
        ),
        support::message(
            "m5",
            Message::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: ToolCallId::new("a"),
                content: json!("文件内容"),
                is_error: false,
            }],
        ),
    ] {
        append(&first, &session_id, message).await;
    }
    first.shutdown().await;

    let second = boot(home.path(), None).await;
    let context = second
        .root
        .service_snapshot::<ContextService>()
        .expect("the context plugin publishes its service");
    context
        .api
        .create_session_context(&session_id)
        .await
        .expect("the context of the restored session is created");
    let assembled = request(&context, &session_id).await;
    assert_eq!(
        without_injected_date(labels(&assembled.messages)),
        [
            "user:hello",
            "assistant:hi",
            "user:<system-reminder>已保存</system-reminder>",
            "assistant:[tool_use read]",
            "user:[tool_result a 文件内容]",
        ],
        "attachments whose provider registered no serializer and extensions stay out of the \
         request, even when their content is a plain string; hook results reach the model as \
         user text"
    );

    // 提供方为 `steer` 和 `file` 登记序列化服务后，同两条落盘的附件按各自的转换结果进入请求。
    register_serializer(&second, "steer", Box::new(SteerSerializer));
    register_serializer(&second, "file", Box::new(NameSerializer));
    let assembled = request(&context, &session_id).await;
    let labels = without_injected_date(labels(&assembled.messages));
    assert_eq!(
        &labels[2..4],
        ["user:先看这个", "user:[file] a.txt"],
        "a serializer registered after the restart derives the model message from the stored \
         metadata: {labels:?}"
    );
    second.shutdown().await;
}

/// 视图里每条消息的「类别:消息标识」；边界与附件同样带标识。
async fn ids_of(process: &Process, session_id: &SessionId) -> Vec<String> {
    process
        .sessions()
        .api
        .get_session_messages(session_id, None)
        .expect("the session has a message view")
        .messages
        .iter()
        .filter(|message| !is_injected_date(message))
        .map(|message| {
            let kind = match message {
                Message::System(_) => "system",
                Message::User(_) => "user",
                Message::Assistant(_) => "assistant",
                Message::Tool(_) => "tool",
                Message::Attachment(_) => "attachment",
                Message::Extension(_) => "extension",
                Message::CompactBoundary(_) => "compact_boundary",
                Message::RevertBoundary(_) => "revert_boundary",
            };
            format!("{kind}:{}", message.head().id.0)
        })
        .collect()
}

/// 升级前写法的一条会话消息：角色在顶层 `type`，内容块以 `type` 判别。
fn legacy_message(index: usize, role: &str, text: &str, cwd: &str) -> Value {
    json!({
        "revision": index,
        "cwd": cwd,
        "isSidechain": false,
        "message": {
            "content": [{"text": text, "type": "text"}],
            "id": format!("msg-{index}"),
            "isApiError": false,
            "kind": "conversation",
            "modelResponseId": null,
            "role": role,
            "stopReason": null,
            "synthesized": false,
            "usage": null,
        },
        "parentUuid": "e63c419b-7292-4e52-9127-711bacfaf5dd",
        "timestamp": "2026-12-03T02:49:03.399Z",
        "type": role,
        "userType": "external",
        "uuid": format!("00000000-0000-4000-8000-{index:012}"),
    })
}

/// 升级前写出的会话文件：首行是独立的版本头，消息体是自定义信封。格式版本改为写在首条条目上
/// 之后，这种文件不再被识别：重启后打开会话按「不支持的格式」失败，而不是读出半截历史。
#[tokio::test]
async fn a_transcript_written_before_this_change_is_rejected_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    // 先由当前版本建好会话（会话元数据库里有它），再把会话文件换成升级前的写法。
    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    // 会话文件随第一条消息落盘（create 只登记待落盘的 init），这里需要一份真实的文件。
    append(&first, &session_id, support::user_message("msg-1", "hello")).await;
    first.shutdown().await;
    let file = session_file(home.path(), &workspace, &session_id);
    let header = fs::read_to_string(&file)
        .expect("the session file exists")
        .lines()
        .next()
        .expect("the first line declares the format version")
        .to_owned();
    assert!(header.contains("\"format\":2"), "{header}");
    let cwd = workspace.to_string_lossy();
    let init = json!({
        "revision": 0_u64,
        "cwd": cwd,
        "isMeta": true,
        "isSidechain": false,
        "message": {
            "cwd": cwd,
            "parentSessionId": null,
            "permissionMode": "default",
            "role": "system",
            "sessionId": SESSION_ID,
            "subtype": "init",
            "version": "0.1.0",
            "workspaceId": "ws-legacy",
        },
        "timestamp": "2026-12-03T02:48:57.143Z",
        "type": "system",
        "userType": "external",
        "uuid": "e63c419b-7292-4e52-9127-711bacfaf5dd",
    });
    // 升级前的文件把格式版本单独写成第一行，其余行是自定义信封的消息条目。
    let lines = [
        init,
        legacy_message(
            1_usize,
            "user",
            "My name is Dana. Reply with exactly: NOTED",
            &cwd,
        ),
        legacy_message(2_usize, "assistant", "NOTED", &cwd),
    ];
    fs::write(
        &file,
        std::iter::once("{\"type\":\"format\",\"version\":2}\n".to_owned())
            .chain(lines.iter().map(|line| format!("{line}\n")))
            .collect::<String>(),
    )
    .unwrap();

    let second = boot(home.path(), None).await;
    let restored = second
        .sessions()
        .api
        .open_session(&session_id, None, None)
        .await;
    assert!(
        restored.is_err(),
        "a pre-change transcript is not read as the current format: {restored:?}"
    );
    second.shutdown().await;
}

/// 附件的消息标识随条目落盘：重启后沿用原标识，重启前拿到的 `messageID` 仍指向同一条附件；
/// 以它为锚点分叉也能命中。
#[tokio::test]
async fn an_attachment_keeps_its_message_id_across_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    append(&first, &session_id, support::user_message("msg-1", "hello")).await;
    // 附件带着空标识写入：写入时按位置分到 `msg-2`。
    let mut steer = support::text_attachment("steer", "先看这个");
    steer.head_mut().id = MessageId(String::new());
    append(&first, &session_id, steer).await;
    append(
        &first,
        &session_id,
        support::assistant_message("msg-3", "hi"),
    )
    .await;
    let ids = ids_of(&first, &session_id).await;
    assert_eq!(ids[0], "user:msg-1");
    let attachment_id = ids[1]
        .strip_prefix("attachment:")
        .unwrap_or_else(|| panic!("the attachment id is tagged: {ids:?}"));
    // 写入时补的标识是 UUID v4，并随条目落盘，恢复时沿用。
    assert!(
        uuid::Uuid::parse_str(attachment_id).is_ok_and(
            |uuid| uuid.get_version_num() == 4 && uuid.get_variant() == uuid::Variant::RFC4122
        ),
        "{attachment_id}"
    );
    assert_eq!(ids[2], "assistant:msg-3");
    let entries = disk_entries(&session_file(home.path(), &workspace, &session_id));
    assert_eq!(
        attachments(&entries, "steer")[0]["messageId"],
        attachment_id,
        "{entries:?}"
    );
    first.shutdown().await;

    let second = boot(home.path(), None).await;
    second
        .sessions()
        .api
        .open_session(&session_id, None, None)
        .await
        .expect("the session is restored from disk");
    assert_eq!(
        ids_of(&second, &session_id).await,
        ids,
        "the attachment keeps the id it had before the restart"
    );
    let fork = second
        .sessions()
        .api
        .fork_session(
            &session_id,
            ForkOptions {
                mode: ForkMode::Clone,
                at_anchor: Some(MessageAnchor::MessageId(MessageId(
                    attachment_id.to_owned(),
                ))),
                ..ForkOptions::default()
            },
        )
        .await
        .expect("the attachment is a valid fork anchor");
    assert_eq!(
        ids_of(&second, &fork.session_id).await,
        ids[..2],
        "the fork carries the messages up to and including the anchored attachment"
    );
    second.shutdown().await;
}

/// 收集器的附件的序列化服务：正文作为一条用户侧文本发给模型。
struct NoteSerializer;

impl AttachmentSerializeService for NoteSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        text_message(attachment)
    }
}

/// 挂一个收集器：轮次开始和结束时各贡献一条文本附件，并像其他提供方一样为自己的附件登记
/// 序列化服务。
async fn mount_collector(process: &mut Process) {
    let listener = Listener::<AttachmentCollectEvent>::mapper(|_, mut payload| async move {
        let text = match payload.phase {
            AttachmentCollectPhase::TurnStart { .. } => Some("attachment:turn_start"),
            AttachmentCollectPhase::TurnEnd { .. } => Some("attachment:turn_end"),
            _ => None,
        };
        if let Some(text) = text {
            payload
                .attachments
                .push(AttachmentMessage::text(NOTE_SUBTYPE, text));
        }
        Ok::<_, CallbackError>(payload)
    });
    mount(
        process,
        FunctionPlugin::new(
            "test.attachment-collector",
            move |run: PluginRunContext, _: Arc<()>| {
                run.on(listener.clone().options(ListenerOptions::global()))
                    .unwrap();
                async { Ok::<_, Infallible>(()) }
            },
        ),
        (),
    )
    .await;
    // 收集器是它产出的附件的提供方：像其他提供方一样，为自己的附件登记序列化服务。
    register_serializer(process, NOTE_SUBTYPE, Box::new(NoteSerializer));
}

async fn mount_runtime(process: &mut Process) {
    mount(
        process,
        codeagent_plugin_session_state::SessionStatePlugin,
        (),
    )
    .await;
    mount(process, AgentRuntimePlugin, None).await;
    process.assert_started();
}

#[tokio::test]
async fn a_turn_reaches_the_model_again_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    // 进程 1：真实运行时跑一轮，收集器在轮次开始和结束时各贡献一条附件；模型回复的
    // 内容块带有完成分片，运行时据此把回复写入会话。
    let mut first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    mount_collector(&mut first).await;
    support::loop_model::mount_block_model(&first.root, &Arc::default()).await;
    mount_runtime(&mut first).await;
    run_turn(&first, &session_id, "hello").await;
    first.shutdown().await;

    // 磁盘：输入与回复按会话消息落盘，收集到的附件各以一条附件条目落盘，内容就是附件的
    // 文本。
    let entries = disk_entries(&session_file(home.path(), &workspace, &session_id));
    let collected = attachments(&entries, NOTE_SUBTYPE)
        .iter()
        .map(|entry| entry["content"].as_str().expect("text metadata").to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        collected,
        ["attachment:turn_start", "attachment:turn_end"],
        "collected attachments are persisted once each: {entries:?}"
    );
    let kinds = entries
        .iter()
        .map(|entry| {
            format!(
                "{}/{}",
                entry["type"].as_str().unwrap_or("?"),
                entry["message"]["type"].as_str().unwrap_or("none")
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "system/none",
            "attachment/date_change",
            "user/none",
            "attachment/note",
            "assistant/message",
            "attachment/note",
        ],
        "the run writes the prompt, the attachments and the reply in session order: {entries:?}"
    );
    assert_eq!(
        entry(&entries, "reply-1")["message"]["content"],
        json!([{ "type": "text", "text": "ok" }]),
        "the reply is stored under the message id of the model response"
    );

    // 进程 2：重启后再跑一轮。第一次模型请求带着重启前落盘的整段对话，附件按用户侧文本
    // 进入请求，新输入排在最后。落盘的附件要进入请求，它的提供方必须在重启后的进程里同样
    // 登记序列化服务；这里只登记，不再收集。
    let calls = support::loop_model::AdapterCallLog::default();
    let mut second = boot(home.path(), None).await;
    register_serializer(&second, NOTE_SUBTYPE, Box::new(NoteSerializer));
    support::loop_model::mount_block_model(&second.root, &calls).await;
    mount_runtime(&mut second).await;
    run_turn(&second, &session_id, "again").await;
    let ours = first_request_labels(&calls);
    assert_eq!(
        ours,
        [
            "user:hello",
            "user:attachment:turn_start",
            "assistant:ok",
            "user:attachment:turn_end",
            "user:again",
        ],
        "the request after the restart carries the stored conversation in session order, then \
         the new prompt"
    );
    second.shutdown().await;
}

/// 同一轮的思考、正文、工具调用分行保存，重开后读侧仍能按回复标识归到一起。
#[tokio::test]
async fn streamed_tool_reply_keeps_block_order_and_usage_after_restart() {
    use model_access_contracts::inference::ContentBlock;

    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let mut first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    let blocks = vec![
        ContentBlock::Thinking {
            thinking: "先看文件".into(),
            signature: None,
        },
        ContentBlock::Text {
            text: "我来读".into(),
            citations: None,
            cache_control: None,
        },
        ContentBlock::ToolUse {
            id: "call-a".into(),
            name: "read".into(),
            input: json!({"path":"a.txt"}),
            caller: None,
            cache_control: None,
        },
    ];
    support::loop_model::mount_scripted_model(&first.root, &Arc::default(), vec![blocks]).await;
    mount_runtime(&mut first).await;
    // 显式声明模型身份：Runtime 把它写进回复的 modelId / providerId，与生产调用方一致。
    support::real_process::run_turn_with_model(
        &first,
        &session_id,
        "hello",
        Some(
            agent_runtime_contracts::execution_and_scheduling::ModelRef::new("test", "test-model"),
        ),
    )
    .await;
    let live = describe_live(&first, &session_id).await;
    first.shutdown().await;

    // 直接解析每个物理行，不能让兼容读取器帮忙去掉独立版本头或合并记录。
    let file = session_file(home.path(), &workspace, &session_id);
    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.ends_with('\n'));
    let entries: Vec<Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(entries[0]["type"], "system");
    assert_eq!(entries[0]["subtype"], "init");
    assert_eq!(entries[0]["format"], 2);
    let mut uuids = BTreeSet::new();
    for row in &entries {
        // !828 起行内不再写 _codeagentRevision：物理行序即修订号，读侧按行序恢复。
        assert!(row.get("_codeagentRevision").is_none());
        assert_eq!(row["sessionId"], SESSION_ID);
        assert!(chrono::DateTime::parse_from_rfc3339(row["timestamp"].as_str().unwrap()).is_ok());
        let uuid = uuid::Uuid::parse_str(row["uuid"].as_str().unwrap()).unwrap();
        assert!(uuids.insert(uuid));
    }
    let entries = entries_without_injected_date(entries);
    let [_, user, thinking, text, call, result, answer] = entries.as_slice() else {
        panic!("应当只有 init、用户输入、三行助手回复、工具结果和最后一条回复");
    };
    assert_eq!(user["isUserPrompt"], true);
    assert_eq!(user["message"]["content"], "hello");
    assert_eq!(result["type"], "user");
    assert!(result.get("isUserPrompt").is_none());
    assert_eq!(
        result["message"]["content"],
        json!([{
            "type":"tool_result", "tool_use_id":"call-a", "is_error":true, "content":"unsupported tool"
        }])
    );
    assert_eq!(answer["type"], "assistant");
    assert_ne!(answer["message"]["id"].as_str().unwrap(), "reply-1");
    assert_eq!(answer["message"]["stopReason"], "end_turn");
    assert_eq!(
        answer["message"]["usage"],
        json!({
            "input_tokens":0, "cache_read_input_tokens":0, "cache_creation_input_tokens":0, "output_tokens":0
        })
    );
    let rows = [thinking, text, call];
    for row in &rows {
        assert_eq!(row["type"], "assistant");
        assert_eq!(row["message"]["role"], "assistant");
        assert_eq!(row["message"]["type"], "message");
        assert_eq!(row["message"]["id"], "reply-1");
        assert_eq!(row["message"]["modelId"], "test-model");
        assert_eq!(row["message"]["providerId"], "test");
        assert_eq!(row["message"]["content"].as_array().unwrap().len(), 1);
    }
    assert_eq!(
        rows[0]["message"]["content"][0],
        json!({"type":"thinking", "thinking":"先看文件"})
    );
    assert_eq!(
        rows[1]["message"]["content"][0],
        json!({"type":"text", "text":"我来读"})
    );
    assert_eq!(
        rows[2]["message"]["content"][0],
        json!({
            "type":"tool_use", "id":"call-a", "name":"read", "input":{"path":"a.txt"}
        })
    );
    for row in &rows[..2] {
        assert!(row["message"].get("usage").is_none());
        assert!(row["message"].get("stopReason").is_none());
    }
    assert_eq!(
        rows[2]["message"]["usage"],
        json!({
            "input_tokens":12, "cache_read_input_tokens":4, "cache_creation_input_tokens":0, "output_tokens":3
        })
    );
    assert_eq!(rows[2]["message"]["stopReason"], "tool_use");

    let routes = support::http::RecordedRoutes::default();
    let second = boot(home.path(), Some(routes.clone())).await;
    assert_eq!(describe_restored(&second, &session_id).await, live);
    assert!(support::http::wait_for_routes(&routes, SESSION_ROUTES).await);
    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    let replies: Vec<_> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["info"]["id"] == "reply-1")
        .collect();
    assert_eq!(replies.len(), 1);
    let parts = replies[0]["parts"].as_array().unwrap();
    assert_eq!(
        parts
            .iter()
            .map(|p| p["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["reasoning", "text", "tool"]
    );
    assert_eq!(parts[0]["text"], "先看文件");
    let info = &replies[0]["info"];
    let user = &body["data"][0]["info"];
    assert_eq!(user["role"], "user");
    assert!(user["id"].is_string());
    assert_eq!(info["parentID"], user["id"]);
    assert_eq!(info["modelID"], "test-model");
    assert_eq!(info["providerID"], "test");
    assert_eq!(info["finish"], "completed");
    assert_eq!(
        info["tokens"],
        json!({"input":12,"output":3,"cacheRead":4,"cacheWrite":0})
    );
    second.shutdown().await;
}

/// 一次回复的思考与正文是分开写入的转录条目，但线上是同一条消息：消息接口按消息 ID 合并成
/// 一个条目，片段按写入顺序串接，用量与结束原因取最后一个块。重复的 ID 会让按 ID 索引的
/// 客户端只认第一条，正文随之丢失。
#[tokio::test]
async fn the_message_endpoint_merges_a_reply_split_into_block_entries() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let routes = support::http::RecordedRoutes::default();
    let process = boot(home.path(), Some(routes.clone())).await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "the session plugin registers its endpoints"
    );
    create_session(&process, &session_id, &workspace).await;

    append(
        &process,
        &session_id,
        support::user_message("user-1", "你好"),
    )
    .await;
    // 请求组装期写进会话的附件（日期、上一轮用量等）落在用户输入之后，不改变这一轮的归属。
    append(
        &process,
        &session_id,
        support::text_attachment("note", "Last response output tokens: 80."),
    )
    .await;
    // 运行时的写入方式：思考块先落盘，正文与用量在流结束时再落一条，两条共用回复标识。
    let mut thought = support::message(
        "reply-1",
        Message::Assistant,
        vec![MessageBlock::Thinking {
            thinking: "先看文件".into(),
        }],
    );
    let meta = &mut thought.conversation_mut().unwrap().head.meta;
    meta.insert("modelId".into(), json!("first-model"));
    meta.insert("providerId".into(), json!("first-provider"));
    append(&process, &session_id, thought).await;
    let mut reply = support::message(
        "reply-1",
        Message::Assistant,
        vec![MessageBlock::Text {
            text: "看完了".into(),
        }],
    );
    if let Some(body) = reply.conversation_mut() {
        body.usage = Some(NormalizedTokenUsage {
            input_tokens: 12,
            output_tokens: 3,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 4,
        });
        body.stop_reason = Some("end_turn".into());
    }
    append(&process, &session_id, reply).await;

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    let merged: Vec<&Value> = body["data"]
        .as_array()
        .expect("the endpoint returns a list")
        .iter()
        .filter(|entry| entry["info"]["id"] == "reply-1")
        .collect();
    assert_eq!(merged.len(), 1_usize, "one entry per message id: {body}");
    let parts = merged[0]["parts"].as_array().expect("parts is a list");
    assert_eq!(
        parts
            .iter()
            .map(|part| part["type"].as_str())
            .collect::<Vec<_>>(),
        [Some("reasoning"), Some("text")],
        "{body}"
    );
    assert_eq!(parts[0]["text"], "先看文件");
    assert_eq!(parts[1]["text"], "看完了");
    // 片段的标识按合并结果重新编号，不同条目里的同号片段不撞名。
    assert_eq!(parts[0]["id"], "reply-1-0");
    assert_eq!(parts[1]["id"], "reply-1-1");
    // 用量与结束原因来自后写入的块。
    assert_eq!(merged[0]["info"]["modelID"], "first-model");
    assert_eq!(merged[0]["info"]["providerID"], "first-provider");
    assert_eq!(merged[0]["info"]["tokens"]["input"], 12);
    assert_eq!(merged[0]["info"]["finish"], "completed");
    // 助手消息带父消息：它回复的那条用户侧消息。客户端按 `parentID` 把正文挂到那一轮。
    assert_eq!(merged[0]["info"]["parentID"], "user-1");
    process.shutdown().await;
}

/// 分叉端点的「不落盘」开关：`disablePersistence` 为真时分叉出来的会话只在内存里，磁盘上没有它的
/// 主转录，但消息视图照常可读、父会话照常登记。
#[tokio::test]
async fn the_fork_endpoint_keeps_an_in_memory_child_out_of_the_transcripts() {
    const FORK: (Method, &str) = (Method::POST, "/api/v1/session/{sessionID}/fork");
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let routes = support::http::RecordedRoutes::default();
    let mut process = boot(home.path(), Some(routes.clone())).await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "the session plugin registers its endpoints"
    );
    create_session(&process, &session_id, &workspace).await;
    append(
        &process,
        &session_id,
        support::user_message("user-1", "你好"),
    )
    .await;

    mount(&mut process, SessionForkPlugin, ()).await;
    assert!(
        support::http::wait_for_route(&routes, FORK.0.clone(), FORK.1).await,
        "the session-fork plugin registers its endpoint"
    );
    let (status, body) = support::http::call(
        &routes,
        FORK,
        &format!("/api/v1/session/{SESSION_ID}/fork"),
        Some(json!({ "disablePersistence": true })),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    let child = SessionId::from(body["id"].as_str().expect("the fork has an id"));
    assert_ne!(child, session_id);
    assert_eq!(body["parentID"], SESSION_ID, "{body}");
    // 磁盘上没有子会话的主转录，源会话的转录仍在。
    assert!(
        !session_file(home.path(), &workspace, &child).exists(),
        "an in-memory fork writes no transcript"
    );
    assert!(
        session_file(home.path(), &workspace, &session_id).exists(),
        "the source keeps its transcript"
    );
    // 消息视图与落盘分叉一致：带着源会话的可达消息。
    let (status, messages) = list_messages(&routes, &child).await;
    assert_eq!(status, 200_u16, "{messages}");
    assert_eq!(messages["data"][0]["info"]["id"], "user-1", "{messages}");
    // `full` 对不落盘形态没有对象可保留：接受入参但不改变内存视图（不是错误）。
    let (status, full) = support::http::call(
        &routes,
        FORK,
        &format!("/api/v1/session/{SESSION_ID}/fork"),
        Some(json!({ "disablePersistence": true, "full": true })),
    )
    .await;
    assert_eq!(status, 200_u16, "{full}");
    let full_child = SessionId::from(full["id"].as_str().expect("the fork has an id"));
    assert!(
        !session_file(home.path(), &workspace, &full_child).exists(),
        "full does not make the child persist"
    );
    process.shutdown().await;
}

/// 固定的历史文件独立于当前写入器，防止读写两侧同时改错却仍能往返。
/// 半行模拟的是下一条消息写到一半，已完成回复的末块不能被连带截断。
#[tokio::test]
async fn frozen_v2_history_survives_recovery_append_and_another_restart() {
    for partial_tail in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let workspace = home.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let id = SessionId::from(SESSION_ID);
        let first = boot(home.path(), None).await;
        create_session(&first, &id, &workspace).await;
        append(&first, &id, support::user_message("seed", "seed")).await;
        first.shutdown().await;

        let file = session_file(home.path(), &workspace, &id);
        let prefix = include_str!("../fixtures/runtime_history.v2.jsonl").replace(
            "\"$WORKSPACE\"",
            &serde_json::to_string(&support::stored_cwd(&workspace)).unwrap(),
        );
        assert!(prefix.ends_with('\n'));
        let tail = if partial_tail {
            r#"{"type":"user","message":{"id":"torn"#
        } else {
            ""
        };
        fs::write(&file, format!("{prefix}{tail}")).unwrap();
        let routes = support::http::RecordedRoutes::default();
        let second = boot(home.path(), Some(routes.clone())).await;
        describe_restored(&second, &id).await;
        assert_eq!(
            view_ids(&second, &id),
            [
                "user-1", "reply-1", "reply-1", "reply-1", "result-1", "reply-2", "reply-2"
            ]
        );
        let view = second
            .sessions()
            .api
            .get_session_messages(&id, None)
            .unwrap();
        let replies: Vec<_> = view
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .map(|m| m.conversation().unwrap())
            .collect();
        assert_eq!(replies.len(), 5);
        for (i, reply) in replies.iter().enumerate() {
            let stop = match i {
                2 => Some("tool_use"),
                4 => Some("end_turn"),
                _ => None,
            };
            assert_eq!(reply.stop_reason.as_deref(), stop);
            assert_eq!(reply.usage.is_some(), stop.is_some());
        }
        assert!(support::http::wait_for_routes(&routes, SESSION_ROUTES).await);
        let (status, body) = list_messages(&routes, &id).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            endpoint_ids(&body),
            ["user-1", "reply-1", "result-1", "reply-2"]
        );
        let messages = body["data"].as_array().unwrap();
        for (index, parent, model, provider, tokens) in [
            (
                1,
                "user-1",
                "test-model",
                "test",
                json!({"input":12,"output":3,"cacheRead":4,"cacheWrite":2}),
            ),
            (
                3,
                "result-1",
                "second-model",
                "second-provider",
                json!({"input":23,"output":9,"cacheRead":5,"cacheWrite":7}),
            ),
        ] {
            let info = &messages[index]["info"];
            assert_eq!(info["parentID"], parent);
            assert_eq!(info["modelID"], model);
            assert_eq!(info["providerID"], provider);
            assert_eq!(info["tokens"], tokens);
            assert_eq!(info["finish"], "completed");
            let parts = messages[index]["parts"].as_array().unwrap();
            assert_eq!(parts.len(), if index == 1 { 3 } else { 2 });
            for (ordinal, part) in parts.iter().enumerate() {
                assert_eq!(
                    part["id"],
                    format!("{}-{ordinal}", info["id"].as_str().unwrap())
                );
                assert_eq!(part["messageID"], info["id"]);
                assert_eq!(part["type"], ["reasoning", "text", "tool"][ordinal]);
            }
        }
        let parts = &messages[1]["parts"];
        assert_eq!(parts[0]["text"], "先看文件");
        assert_eq!(parts[1]["text"], "我来读");
        assert_eq!(parts[2]["callID"], "call-a");
        assert_eq!(parts[2]["state"]["input"], json!({"path":"a.txt"}));
        assert_eq!(parts[2]["state"]["status"], "error");
        assert_eq!(parts[2]["state"]["error"], "unsupported tool");
        assert_eq!(messages[3]["parts"][0]["text"], "工具失败，不能编造内容");
        assert_eq!(
            messages[3]["parts"][1]["text"],
            "未读到文件。\n请检查工具配置。"
        );
        append(&second, &id, support::user_message("user-2", "继续")).await;
        second.shutdown().await;

        let disk = fs::read_to_string(&file).unwrap();
        let suffix = disk.strip_prefix(&prefix).expect("续写不改动完整的历史行");
        let next: Value = serde_json::from_str(suffix).unwrap();
        // Legacy Runtime files keep `_codeagentRevision` when they are appended.
        assert_eq!(next["_codeagentRevision"], 8);
        assert!(next.get("revision").is_none());
        assert_eq!(next["message"]["id"], "user-2");
        let routes = support::http::RecordedRoutes::default();
        let third = boot(home.path(), Some(routes.clone())).await;
        describe_restored(&third, &id).await;
        assert!(support::http::wait_for_routes(&routes, SESSION_ROUTES).await);
        let (status, reread) = list_messages(&routes, &id).await;
        assert_eq!(status, 200);
        let (last, history) = reread["data"].as_array().unwrap().split_last().unwrap();
        assert_eq!(history, messages);
        assert_eq!(last["info"]["id"], "user-2");
        assert_eq!(last["parts"][0]["text"], "继续");
        third.shutdown().await;
    }
}

/// Runtime 把非成功终态（取消、断流、失败、被重试取代）也写成 stopReason。磁盘上原样保留，
/// 消息接口不能把它们投影成 `completed`——否则读历史时一次失败会显示成正常完成，等于在 wire
/// 层再次丢失停止原因。
#[tokio::test]
async fn non_success_stop_reasons_are_kept_on_disk_and_projected_as_error_on_the_wire() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let routes = support::http::RecordedRoutes::default();
    let process = boot(home.path(), Some(routes.clone())).await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "the session plugin registers its endpoints"
    );
    create_session(&process, &session_id, &workspace).await;

    let cases: [(&str, &str, &str); 5] = [
        ("reply-ok", "end_turn", "completed"),
        ("reply-cancelled", "cancelled", "error"),
        ("reply-truncated", "truncated", "error"),
        ("reply-failed", "error:Internal", "error"),
        ("reply-abandoned", "abandoned", "error"),
    ];
    for (id, stop_reason, _) in cases {
        let mut message = support::message(
            id,
            Message::Assistant,
            vec![MessageBlock::Text {
                text: format!("body of {id}"),
            }],
        );
        message.conversation_mut().unwrap().stop_reason = Some(stop_reason.to_owned());
        append(&process, &session_id, message).await;
    }

    // 存储：stopReason 逐字保留，不被改写成别的值。
    // !736 之后会话存储写 mmap 分段而不是单个 .v2.jsonl，因此通过会话服务读取持久化事实，
    // 不再断言原始文件布局（那是存储实现细节，不属于兼容契约）。
    let stored = process
        .sessions()
        .api
        .get_session_messages(&session_id, None)
        .expect("the session is readable");
    for (id, stop_reason, _) in cases {
        let message = stored
            .messages
            .iter()
            .find(|m| m.head().id.0 == id)
            .unwrap_or_else(|| panic!("{id} must be persisted"));
        assert_eq!(
            message.conversation().unwrap().stop_reason.as_deref(),
            Some(stop_reason),
            "the stored stop reason must survive verbatim for {id}"
        );
    }

    // 线上：成功终态是 completed，四种非成功终态都是 error。
    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    let data = body["data"]
        .as_array()
        .expect("the endpoint returns a list");
    for (id, _, expected_finish) in cases {
        let item = data
            .iter()
            .find(|entry| entry["info"]["id"] == id)
            .unwrap_or_else(|| panic!("{id} must be listed: {body}"));
        assert_eq!(
            item["info"]["finish"], expected_finish,
            "wire finish for {id}"
        );
    }
    process.shutdown().await;
}
