//! 会话消息格式的黑盒验证：挂真实的插件栈（transcript + JSONL 后端 + session + context +
//! context-attachments，端到端用例再加 agent-runtime），数据落在真实的 JSONL 文件里，只经
//! 公开的服务、HTTP 端点和磁盘文件驱动与断言。会话、转录与上下文都不用替身。
//!
//! 每个用例都经过一次「重启」：卸载全部插件后，在同一份配置根目录上重新挂载，只凭磁盘
//! 恢复。与 `session_attachment_blackbox` 的区别：那里直接装配 `Session`，只覆盖附件条目；
//! 这里覆盖每一种消息，以及分叉、回退、压缩、导出、消息端点和重启后的模型请求。

mod support;

use context_management_contracts::session::MessageExt;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_plugin_http::Method;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionOutcome,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use axum::{body::Body, extract::Request};
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session::config::sanitize_path;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use codeagent_plugin_session_management::plugin::codeagent::context::ContextPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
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
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::{
    CreateSessionParams, ForkMode, ForkOptions, MessageAnchor, MessageRange,
};
use context_management_contracts::session::{
    AttachmentMessage, Message, MessageBlock, MessageId, SessionError,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{QuerySource, ToolCallId};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    CallbackError, Context, FiberHandle, Listener, ListenerOptions, Plugin, PluginRunContext,
    Runtime,
};
use core_contracts::SessionId;
use http_body_util::BodyExt;
use model_access_contracts::inference::{AdapterMessage, ContentBlock, MessageContent, Role};
use serde_json::{Value, json};
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 单测写盘上限：只用来构造零延迟的写入配置。
const WRITE_LIMIT: usize = 100 * 1024 * 1024;

/// 会话插件在 v1 与 v2 各注册 4 个端点。
const SESSION_ROUTES: usize = 4 * 2;

/// 测试收集器使用的提供方类型。
const NOTE_SUBTYPE: &str = "note";

const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/message");

/// 一次「进程」：真实插件栈和它的运行时。结束时经 [`Process::shutdown`] 逆序卸载。
struct Process {
    fibers: Vec<FiberHandle>,
    root: Context,
    runtime: Runtime,
}

impl Process {
    /// 会话服务。
    fn sessions(&self) -> Arc<SessionService> {
        self.root
            .service_snapshot::<SessionService>()
            .expect("the session plugin publishes its service")
    }

    /// 逆序卸载全部插件，再释放运行时：模拟进程退出。
    async fn shutdown(mut self) {
        for fiber in self.fibers.drain(..).rev() {
            fiber.dispose().await.expect("the plugin stops");
        }
        drop(self.runtime);
    }
}

/// 在配置根目录 `home` 上启动一个进程：真实插件栈，会话文件写在 `home/projects` 下。
async fn boot(home: &Path, routes: Option<support::http::RecordedRoutes>) -> Process {
    boot_with_settings(home, routes, None).await
}

/// 与 [`boot`] 相同，但可先挂真实的设置插件：`user_settings` 是用户设置文件的内容，
/// `showPreCompactMessages` 之类的设置项因此按真实配置模块的默认值与合并规则生效。
async fn boot_with_settings(
    home: &Path,
    routes: Option<support::http::RecordedRoutes>,
    user_settings: Option<&str>,
) -> Process {
    let (runtime, root) = support::runtime();
    let mut fibers = Vec::new();
    if let Some(routes) = routes {
        fibers.push(
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap(),
        );
    }
    fibers.push(root.plugin(Transcript::new(), ()).await.unwrap());
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home),
        Duration::ZERO,
        WRITE_LIMIT,
    ));
    root.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .register_store(Box::new(SharedJsonlStore::new(store)))
        .expect("a fresh transcript accepts its first backend");
    fibers.push(
        root.plugin(
            SessionMetaPlugin,
            SessionMetaConfig {
                db_path: Some(home.join("session_meta.db")),
                ..Default::default()
            },
        )
        .await
        .unwrap(),
    );
    if let Some(body) = user_settings {
        let user_dir = home.join("settings").join("user");
        fs::create_dir_all(&user_dir).unwrap();
        fs::write(user_dir.join("settings.json"), body).unwrap();
        let paths = codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths {
            home_dir: home.join("settings"),
            user_dir,
            additional_dir: None,
        };
        fibers.push(
            root.plugin(
                codeagent_plugin_configuration_and_feature_flags::SettingsPlugin,
                Some(paths),
            )
            .await
            .unwrap(),
        );
    }
    fibers.push(
        root.plugin(SessionPlugin, support::test_config(home))
            .await
            .unwrap(),
    );
    fibers.push(
        root.plugin(
            support::prompt::FakePromptPlugin,
            support::prompt::FakePrompt::new("SYS"),
        )
        .await
        .unwrap(),
    );
    fibers.push(root.plugin(ContextAttachmentsPlugin, ()).await.unwrap());
    fibers.push(root.plugin(ContextPlugin, ()).await.unwrap());
    Process {
        fibers,
        root,
        runtime,
    }
}

/// 在进程上再挂一个插件，随进程一起卸载。
async fn mount<P: Plugin>(process: &mut Process, plugin: P, config: P::Config) {
    let fiber = process
        .root
        .plugin(plugin, config)
        .await
        .expect("the plugin starts");
    process.fibers.push(fiber);
}

/// 建一个工作目录为 `workspace` 的会话。
async fn create_session(process: &Process, session_id: &SessionId, workspace: &Path) {
    process
        .sessions()
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(workspace.to_path_buf()),
            ..Default::default()
        })
        .await
        .expect("the session is created");
}

/// 追加一条消息。
async fn append(process: &Process, session_id: &SessionId, message: Message) {
    process
        .sessions()
        .api
        .append_message(session_id, message, None)
        .await
        .expect("the message is appended");
}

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

/// 视图里每条消息的简写：会话消息写「类别[来源细分]:消息标识:内容块」，附件与扩展写
/// 「类别/提供方类型:元数据」，边界只写类别。
fn describe(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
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

/// 会话文件：`{config_home}/projects/{sanitize(cwd)}/{session_id}.jsonl`。
fn session_file(home: &Path, cwd: &Path, session: &SessionId) -> PathBuf {
    home.join("projects")
        .join(sanitize_path(&support::stored_cwd(cwd)))
        .join(format!("{session}.jsonl"))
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

/// 磁盘上指定提供方类型的附件条目。
fn attachments<'a>(entries: &'a [Value], subtype: &str) -> Vec<&'a Value> {
    entries
        .iter()
        .filter(|entry| entry["type"] == "attachment" && entry["subtype"] == subtype)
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
    vec![
        support::user_message("msg-1", "帮我看看这个文件"),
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

    // 磁盘形态：init 记录排第一；每类消息有自己的 `type`；内容块带 `part_type`；来源细分、
    // 提供方类型与元数据写在条目顶层；附件与扩展没有 `message` 信封；旧格式的字段不再出现。
    let file = session_file(home.path(), &workspace, &session_id);
    let raw = fs::read_to_string(&file).expect("the session file exists");
    for line in raw.lines() {
        for legacy in ["\"role\"", "\"kind\"", "\"partType\""] {
            assert!(
                !line.contains(legacy),
                "no entry carries the legacy field {legacy}: {line}"
            );
        }
    }
    let entries = disk_entries(&file);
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
    assert_eq!(
        user["message"]["content"],
        json!([{ "part_type": "text", "text": "帮我看看这个文件" }])
    );
    assert!(user["message"].get("role").is_none(), "{user}");

    let assistant = entry(&entries, "msg-2");
    assert_eq!(assistant["type"], "assistant");
    assert_eq!(
        assistant["message"]["content"],
        json!([
            { "part_type": "text", "text": "我来读" },
            { "part_type": "tool_use", "id": "a", "name": "read", "input": { "path": "a.txt" } }
        ])
    );

    let tool = entry(&entries, "msg-3");
    assert_eq!(tool["type"], "tool");
    assert_eq!(
        tool["message"]["content"],
        json!([{
            "part_type": "tool_result",
            "tool_use_id": "a",
            "content": "文件内容",
            "is_error": false
        }])
    );

    assert_eq!(entry(&entries, "msg-4")["subtype"], "command");
    assert_eq!(entry(&entries, "msg-5")["subtype"], "hook_result");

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
    assert_eq!(extension["subtype"], "memory");
    assert_eq!(extension["content"], json!({ "note": "记住这一点" }));
    assert!(extension.get("message").is_none(), "{extension}");

    let steers = attachments(&entries, "steer");
    assert_eq!(steers.len(), 1_usize, "{entries:?}");
    assert_eq!(steers[0]["content"], "先看这个");
    assert!(steers[0].get("message").is_none(), "{}", steers[0]);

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
    let entries = disk_entries(&session_file(home.path(), &workspace, &session_id));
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
    let entries = disk_entries(&file);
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
        labels(&assembled.messages),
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

/// 模型请求里每条消息的简写：`角色:内容`，工具调用写成 `[tool_use 名称]`，工具结果写成
/// `[tool_result 标识 文本]`。
fn labels(messages: &[AdapterMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|message| {
            let role = match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                role => return format!("{role:?}:"),
            };
            let content = match &message.content {
                MessageContent::Text(text) => text.clone(),
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text, .. } => text.clone(),
                        ContentBlock::ToolUse { name, .. } => format!("[tool_use {name}]"),
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => format!(
                            "[tool_result {tool_use_id} {}]",
                            content
                                .as_ref()
                                .map_or(String::new(), |content| match content {
                                    MessageContent::Text(text) => text.clone(),
                                    other => format!("{other:?}"),
                                })
                        ),
                        block => format!("[{block:?}]"),
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            };
            format!("{role}:{content}")
        })
        .collect()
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
        labels(&assembled.messages),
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
    let labels = labels(&assembled.messages);
    assert_eq!(
        &labels[2..4],
        ["user:先看这个", "user:[file] a.txt"],
        "a serializer registered after the restart derives the model message from the stored \
         metadata: {labels:?}"
    );
    second.shutdown().await;
}

/// 消息接口里每条消息的「角色:文本片段」，按消息顺序。
fn listed_texts(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .expect("data is an array")
        .iter()
        .map(|message| {
            let text = message["parts"]
                .as_array()
                .expect("every message carries its parts")
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{}:{text}",
                message["info"]["role"].as_str().unwrap_or_default()
            )
        })
        .collect()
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
        "_codeagentRevision": index,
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

/// 升级前写出的会话文件：init 是 `isMeta=true`、会话上下文在 `message` 里的系统记录，内容块以
/// `type` 判别。重启后消息内容、会话上下文、消息接口和模型请求都按原样恢复；旧格式的附件条目
/// （`type=attachment`，载荷在顶层 `attachment`）不在恢复范围内。
#[tokio::test]
async fn a_transcript_written_before_this_change_is_still_read_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);

    // 先由当前版本建好会话（会话元数据库里有它），再把会话文件换成升级前的写法。
    let first = boot(home.path(), None).await;
    create_session(&first, &session_id, &workspace).await;
    first.shutdown().await;
    // 版本头由转录层维护，升级前的文件同样带着它；这里沿用当前版本写出的版本头。
    let file = session_file(home.path(), &workspace, &session_id);
    let header = fs::read_to_string(&file)
        .expect("the session file exists")
        .lines()
        .next()
        .expect("the first line is the format header")
        .to_owned();
    assert!(header.contains("\"format\""), "{header}");
    let cwd = workspace.to_string_lossy();
    let init = json!({
        "_codeagentRevision": 0_u64,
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
    let legacy_attachment = json!({
        "_codeagentRevision": 5_u64,
        "cwd": cwd,
        "attachment": {"type": "date_change", "content": "2026-12-03"},
        "isSidechain": false,
        "timestamp": "2026-12-03T02:49:23.000Z",
        "type": "attachment",
        "userType": "external",
        "uuid": "00000000-0000-4000-8000-000000000005",
    });
    let lines = [
        init,
        legacy_message(
            1_usize,
            "user",
            "My name is Dana. Reply with exactly: NOTED",
            &cwd,
        ),
        legacy_message(2_usize, "assistant", "NOTED", &cwd),
        legacy_message(
            3_usize,
            "user",
            "What is my name? Reply with only the name.",
            &cwd,
        ),
        legacy_message(4_usize, "assistant", "Dana", &cwd),
        legacy_attachment,
    ];
    fs::write(
        &file,
        std::iter::once(format!("{header}\n"))
            .chain(lines.iter().map(|line| format!("{line}\n")))
            .collect::<String>(),
    )
    .unwrap();

    let routes = support::http::RecordedRoutes::default();
    let second = boot(home.path(), Some(routes.clone())).await;
    assert_eq!(
        disk_entries(&file).len(),
        lines.len(),
        "the header is stripped and every legacy entry is kept on disk"
    );
    assert_eq!(
        describe_restored(&second, &session_id).await,
        [
            "user:msg-1:[Text { text: \"My name is Dana. Reply with exactly: NOTED\" }]",
            "assistant:msg-2:[Text { text: \"NOTED\" }]",
            "user:msg-3:[Text { text: \"What is my name? Reply with only the name.\" }]",
            "assistant:msg-4:[Text { text: \"Dana\" }]",
        ],
        "the message content is read from the legacy blocks and the legacy attachment is dropped"
    );

    // 会话上下文来自旧 init 记录里的 `message`。
    let sessions = second.sessions();
    assert_eq!(sessions.api.get_create_cwd(&session_id).unwrap(), workspace);
    assert_eq!(
        sessions.api.get_workspace_id(&session_id).unwrap(),
        Some(core_contracts::WorkspaceId::from("ws-legacy"))
    );

    // 消息接口与模型请求都带着恢复出来的对话。
    support::http::wait_for_routes(&routes, SESSION_ROUTES).await;
    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        listed_texts(&body),
        [
            "user:My name is Dana. Reply with exactly: NOTED",
            "assistant:NOTED",
            "user:What is my name? Reply with only the name.",
            "assistant:Dana",
        ]
    );
    let context = second
        .root
        .service_snapshot::<ContextService>()
        .expect("the context plugin publishes its service");
    assert_eq!(
        labels(&request(&context, &session_id).await.messages),
        [
            "user:My name is Dana. Reply with exactly: NOTED",
            "assistant:NOTED",
            "user:What is my name? Reply with only the name.",
            "assistant:Dana",
        ]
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

/// 跑一轮对话并等到结束。
async fn run_turn(process: &Process, session_id: &SessionId, prompt: &str) {
    let runtime_service = process
        .root
        .service_snapshot::<AgentRuntimeService>()
        .expect("the agent runtime publishes its service");
    let receipt = runtime_service
        .api
        .run_agent(RunAgentRequest::new(
            session_id.clone(),
            Prompt::text(prompt),
            AgentOptions::new("a".into(), "assistant"),
        ))
        .await
        .expect("the run is accepted");
    let report = runtime_service
        .api
        .wait_submission(session_id, &receipt.submission_id)
        .await
        .expect("the run finishes");
    assert!(
        matches!(report.outcome, SubmissionOutcome::Executed(_)),
        "the run executes to the end: {report:?}"
    );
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
    mount(&mut first, AgentRuntimePlugin, None).await;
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
                entry["subtype"].as_str().unwrap_or("none")
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "system/init",
            "attachment/date_change",
            "user/none",
            "attachment/note",
            "assistant/none",
            "attachment/note",
        ],
        "the run writes the prompt, the attachments and the reply in session order: {entries:?}"
    );
    assert_eq!(
        entry(&entries, "reply-1")["message"]["content"],
        json!([{ "part_type": "text", "text": "ok" }]),
        "the reply is stored under the message id of the model response"
    );

    // 进程 2：重启后再跑一轮。第一次模型请求带着重启前落盘的整段对话，附件按用户侧文本
    // 进入请求，新输入排在最后。落盘的附件要进入请求，它的提供方必须在重启后的进程里同样
    // 登记序列化服务；这里只登记，不再收集。
    let calls = support::loop_model::AdapterCallLog::default();
    let mut second = boot(home.path(), None).await;
    register_serializer(&second, NOTE_SUBTYPE, Box::new(NoteSerializer));
    support::loop_model::mount_block_model(&second.root, &calls).await;
    mount(&mut second, AgentRuntimePlugin, None).await;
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
    append(
        &process,
        &session_id,
        support::message(
            "reply-1",
            Message::Assistant,
            vec![MessageBlock::Thinking {
                thinking: "先看文件".into(),
            }],
        ),
    )
    .await;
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
    assert_eq!(merged[0]["info"]["tokens"]["input"], 12);
    assert_eq!(merged[0]["info"]["finish"], "completed");
    // 助手消息带父消息：它回复的那条用户侧消息。客户端按 `parentID` 把正文挂到那一轮。
    assert_eq!(merged[0]["info"]["parentID"], "user-1");
    process.shutdown().await;
}

/// 第一次模型请求里每条消息的简写，去掉日期附件（它的内容随当天变化）。
fn first_request_labels(calls: &support::loop_model::AdapterCallLog) -> Vec<String> {
    let calls = calls.lock().unwrap();
    let request = calls.first().expect("the turn sends a model request");
    labels(&request.messages)
        .into_iter()
        .filter(|label| !label.contains("Today's date is now"))
        .collect()
}
