//! `session-fork` 的集成测试：真实 JSONL 后端（提供 fork 能力）+ 真实 `session` 插件 + 假元数据存储。
//!
//! 覆盖 clone（完整 / 从压缩边界开始）、branch（基线指针 + 读时回放）、子代理形态落盘与重启恢复、
//! 锚点截断、`session/created` 补发、下级会话查询与错误分支。全部断言经公开接口完成；时间与随机源
//! 与 `codeagent_session` 一致（递增计数器），因此新会话 ID 是固定序列。

#[path = "support/mod.rs"]
mod support;
use context_management_contracts::session::MessageExt;
use support::*;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session::{Clock, Random, Session};
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use context_management_contracts::session::session::{
    CreateSessionParams, ForkError, ForkMode, ForkOptions, ForkOutcome, MessageView, SessionApi,
};
use context_management_contracts::session::session_meta::{MetaValue, SessionMetaApi};
use context_management_contracts::session::{
    Message, MessageAnchor, MessageBlock, MessageId, MessageRange, SessionError,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{
    ReadOptions, ReadParams, TranscriptApi, TranscriptTarget,
};
use core_contracts::SessionId;

/// 测试台：一个项目目录 + 一套 JSONL 后端 + 真实的 session / session-fork 业务实现。
struct Harness {
    _dir: Option<tempfile::TempDir>,
    root: PathBuf,
    cwd: PathBuf,
    service: Arc<TranscriptService>,
    session: Session,
    meta: FakeMetaApi,
    /// 会话生命周期事件出口的记录：fork 经由 `Session` 自己的 sink 发布 `session/created`。
    sink_events: Arc<Mutex<Vec<RecordedEvent>>>,
}

impl Harness {
    /// 该会话的 `session/created` 附带参数；没发过则为 `None`。
    fn created_params(
        &self,
        session_id: &SessionId,
    ) -> Option<std::collections::BTreeMap<String, serde_json::Value>> {
        self.sink_events
            .lock()
            .unwrap()
            .iter()
            .find_map(|event| match event {
                RecordedEvent::Created(payload) if &payload.session_id == session_id => {
                    Some(payload.params.clone())
                }
                _ => None,
            })
    }

    /// 该会话发布了几次 `session/created`；正常是 1 次（源会话由 create_session 各发一次）。
    fn created_count(&self, session_id: &SessionId) -> usize {
        self.sink_events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(event, RecordedEvent::Created(payload) if &payload.session_id == session_id)
            })
            .count()
    }
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    build(&root, Some(dir))
}

/// 在同一个配置根目录上重新装配一套组件：用于验证「重启后仍能恢复 fork 出来的会话」。
fn restarted_harness(root: &Path) -> Harness {
    build(root, None)
}

/// 在 `root` 上装配一整套组件；`dir` 只用于让临时目录活到测试结束。
fn build(root: &Path, dir: Option<tempfile::TempDir>) -> Harness {
    let cwd = root.join("work");
    // 工作目录必须是真实目录：会话创建会校验 cwd 是否存在。
    std::fs::create_dir_all(&cwd).unwrap();
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(root),
        Duration::ZERO,
        100 * 1024 * 1024,
    ));
    let transcript = Transcript::new();
    let shared = SharedJsonlStore::new(Arc::clone(&store));
    transcript
        .register_store(Box::new(shared.clone()))
        .expect("a fresh transcript accepts its first backend");
    let pending = transcript.pending_inits();
    let service = Arc::new(TranscriptService {
        api: Box::new(transcript),
    });
    let (meta_service, meta) = meta_service();
    let sink_events: Arc<Mutex<Vec<RecordedEvent>>> = Arc::default();
    let sink = RecordingEventSink {
        events: Arc::clone(&sink_events),
        fail: Arc::new(AtomicBool::new(false)),
    };
    let session = Session::new(
        Arc::clone(&service),
        meta_service,
        Arc::new(sink),
        test_config(root),
        pending,
    )
    .with_clock(counting_clock())
    .with_random(counting_random());
    Harness {
        _dir: dir,
        root: root.to_path_buf(),
        cwd,
        service,
        session,
        meta,
        sink_events,
    }
}

/// 每次调用 +1 的随机源计数器，首值与 `codeagent_session` 相同（固定会话 ID 序列）。
fn counting_random() -> Random {
    let counter = Mutex::new(0xaa_u128);
    Arc::new(move || {
        let mut value = counter.lock().unwrap();
        let current = *value;
        *value += 1;
        current
    })
}

/// 每次调用 +1 的毫秒计数器时钟。
fn counting_clock() -> Clock {
    let ticks = Mutex::new(1_735_670_000_000_u64);
    Arc::new(move || {
        let mut tick = ticks.lock().unwrap();
        let now_ms = *tick;
        *tick += 1;
        let iso = chrono::DateTime::from_timestamp_millis(i64::try_from(now_ms).unwrap())
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        (now_ms, iso)
    })
}

/// 在测试台的工作目录下创建会话。
async fn create(h: &Harness, id: &str) -> SessionId {
    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(SessionId::from(id)),
            cwd: Some(h.cwd.clone()),
            ..CreateSessionParams::default()
        })
        .await
        .unwrap();
    handle.context.session_id
}

/// 追加一条 id 与文本都是 `id` 的 user 消息。
async fn append(h: &Harness, session_id: &SessionId, id: &str) {
    h.session
        .append_message(session_id, user_message(id, id), None)
        .await
        .unwrap();
}

/// 消息视图里的消息 ID。
fn ids(view: &MessageView) -> Vec<String> {
    view.messages
        .iter()
        .map(|m| m.head().id.0.clone())
        .collect()
}

/// 读取会话的消息视图。
fn view(h: &Harness, session_id: &SessionId) -> MessageView {
    h.session
        .get_session_messages(session_id, None)
        .expect("session messages")
}

/// `ForkOptions` 的便捷构造。
fn options(mode: ForkMode) -> ForkOptions {
    ForkOptions {
        mode,
        ..ForkOptions::default()
    }
}
/// 落盘分叉的目标转录路径：只有不落盘分叉才是 `None`，本文件的用例都走落盘形态。
fn transcript_path(outcome: &ForkOutcome) -> &Path {
    outcome
        .path
        .as_deref()
        .expect("a persisted fork writes a transcript file")
}

/// 把会话的历史视图（含回退死分支）读成条目，用于断言文件里到底复制了什么。
async fn history_uuids(h: &Harness, session_id: &SessionId) -> HashSet<String> {
    let params = ReadParams {
        opts: ReadOptions {
            keep_dead_branches: true,
            ..ReadOptions::default()
        },
        ..ReadParams::default()
    };
    let records = h
        .transcript_api()
        .read_events(&TranscriptTarget::Session(session_id.clone()), &params)
        .await
        .unwrap();
    records
        .iter()
        .filter_map(|record| {
            record
                .entry
                .get("uuid")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

impl Harness {
    fn transcript_api(&self) -> &dyn TranscriptApi {
        self.service.api.as_ref()
    }
}

#[tokio::test]
async fn clone_copies_the_whole_context_and_keeps_the_source_intact() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    append(&h, &source, "msg-2").await;

    let outcome = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                full: Some(true),
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.mode, ForkMode::Clone);
    assert_eq!(outcome.parent_session_id, source);
    assert_eq!(outcome.copied_records, 2, "两条消息记录被复制");
    assert!(transcript_path(&outcome).exists(), "目标转录已落盘");
    assert!(
        transcript_path(&outcome).ends_with(format!("{}.jsonl", outcome.session_id.as_str())),
        "clone 的目标文件是会话主转录"
    );
    assert_eq!(
        ids(&view(&h, &outcome.session_id)),
        ["msg-1", "msg-2"],
        "新会话的消息视图与源会话一致"
    );
    assert_eq!(
        ids(&view(&h, &source)),
        ["msg-1", "msg-2"],
        "源会话不受影响"
    );
    // 分叉出来的会话对订阅方是一次新建：补发一次 `session/created`，并带上来源信息。
    let created = h
        .created_params(&outcome.session_id)
        .expect("session/created 已补发");
    assert_eq!(
        created
            .get("parentSessionId")
            .and_then(serde_json::Value::as_str),
        Some(source.as_str())
    );
    assert_eq!(
        created.get("forkMode").and_then(serde_json::Value::as_str),
        Some("clone")
    );
    assert_eq!(
        h.created_count(&outcome.session_id),
        1,
        "分叉出的会话恰好发布一次 session/created"
    );
}

#[tokio::test]
async fn branch_reads_the_parent_baseline_then_its_own_records() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    append(&h, &source, "msg-2").await;

    let outcome = h
        .session
        .fork_session(&source, options(ForkMode::Branch))
        .await
        .unwrap();
    assert_eq!(outcome.copied_records, 0, "branch 不复制记录");
    assert_eq!(
        h.created_params(&outcome.session_id)
            .and_then(|params| params.get("forkMode").cloned())
            .and_then(|value| value.as_str().map(str::to_owned)),
        Some("branch".to_owned())
    );

    // 头部：版本头之后紧跟一行指向源会话的基线指针。
    let text = std::fs::read_to_string(transcript_path(&outcome)).unwrap();
    let mut lines = text.lines();
    assert!(lines.next().unwrap().contains("\"format\""));
    let pointer = lines.next().expect("branch pointer line");
    assert!(pointer.contains("\"type\":\"branch\""));
    assert!(pointer.contains("\"parentSessionId\":\"11111111-1111-4111-8111-111111111111\""));
    assert!(pointer.contains("\"parentRevision\":"));

    assert_eq!(
        ids(&view(&h, &outcome.session_id)),
        ["msg-1", "msg-2"],
        "读新会话时先回放源会话基线"
    );

    append(&h, &outcome.session_id, "msg-3").await;
    assert_eq!(
        ids(&view(&h, &outcome.session_id)),
        ["msg-1", "msg-2", "msg-3"],
        "自身记录接在基线之后"
    );
    assert_eq!(
        ids(&view(&h, &source)),
        ["msg-1", "msg-2"],
        "分支不写源会话"
    );

    // 关掉再打开：恢复链同样先读基线。
    h.session
        .close_session(&outcome.session_id, None)
        .await
        .unwrap();
    h.session
        .open_session(&outcome.session_id, None, None)
        .await
        .unwrap();
    assert_eq!(
        ids(&view(&h, &outcome.session_id)),
        ["msg-1", "msg-2", "msg-3"]
    );
}

#[tokio::test]
async fn branch_fork_is_restorable_after_restart() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    let child = h
        .session
        .fork_session(&source, options(ForkMode::Branch))
        .await
        .unwrap()
        .session_id;
    append(&h, &child, "msg-2").await;

    // 换一套组件（新的后端实例与空的会话注册表）读取同一份磁盘数据。
    let restarted = restarted_harness(&h.root);
    let opened = restarted
        .session
        .open_session(&child, None, None)
        .await
        .unwrap();
    assert_eq!(opened.context.session_id, child);
    assert_eq!(
        ids(&view(&restarted, &child)),
        ["msg-1", "msg-2"],
        "重启后仍按基线 + 自身增量恢复"
    );
}

#[tokio::test]
async fn agent_fork_stores_the_transcript_under_the_session_subagents_directory() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    append(&h, &source, "msg-2").await;

    let agent_id = "0a0b1c";
    let outcome = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                agent_id: Some(agent_id.to_owned()),
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap();

    // 项目目录由源会话记录的工作目录（解析后的真实路径）推导。
    let project_dir =
        test_config(&h.root).session_project_dir(&h.session.get_cwd(&source).unwrap());
    // 新形态：转录挂在**源会话目录**下，文件名用子会话 ID。
    let expected = Path::new(&project_dir)
        .join(source.as_str())
        .join("subagents")
        .join(format!("agent-{}.jsonl", outcome.session_id.as_str()));
    assert_eq!(
        transcript_path(&outcome),
        expected,
        "子代理形态落在源会话目录的 subagents 目录"
    );
    assert_eq!(ids(&view(&h, &outcome.session_id)), ["msg-1", "msg-2"]);
    assert_eq!(
        h.created_params(&outcome.session_id)
            .and_then(|params| params.get("agentId").cloned())
            .and_then(|value| value.as_str().map(str::to_owned)),
        Some(agent_id.to_owned()),
        "子代理形态的来源信息随事件带出"
    );

    let listed = h.transcript_api().list_transcripts(None).await.unwrap();
    assert!(
        listed.iter().all(|s| s.session_id != outcome.session_id),
        "子代理形态不进主转录扫描（会话列表只扫项目目录一级的主文件）"
    );

    // 重启后按会话 ID 找回同一份转录。
    let restarted = restarted_harness(&h.root);
    restarted
        .session
        .open_session(&outcome.session_id, None, None)
        .await
        .unwrap();
    assert_eq!(
        ids(&view(&restarted, &outcome.session_id)),
        ["msg-1", "msg-2"]
    );
}

#[tokio::test]
async fn branch_fork_can_also_use_the_subagent_layout() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;

    // 两种选项正交：branch 决定内容形态，agent_id 决定落盘位置。
    let outcome = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                agent_id: Some("0a0b1c".to_owned()),
                ..options(ForkMode::Branch)
            },
        )
        .await
        .unwrap();
    let text = std::fs::read_to_string(transcript_path(&outcome)).unwrap();
    assert!(text.contains("\"type\":\"branch\""), "头部仍然是基线指针");
    assert_eq!(ids(&view(&h, &outcome.session_id)), ["msg-1"]);
    append(&h, &outcome.session_id, "msg-2").await;
    assert_eq!(ids(&view(&h, &outcome.session_id)), ["msg-1", "msg-2"]);

    // 子代理形态同样记录父会话，能被下级会话查询找到。
    let children = h.session.list_children(&source).await.unwrap();
    assert!(
        children
            .iter()
            .any(|child| child.info.id == outcome.session_id)
    );
}

#[tokio::test]
async fn branch_child_survives_a_deleted_parent_with_its_own_records() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    let child = h
        .session
        .fork_session(&source, options(ForkMode::Branch))
        .await
        .unwrap()
        .session_id;
    append(&h, &child, "msg-2").await;

    // 父会话被删除后基线读空：分支退化为只剩自身增量，而不是整体读取失败。
    h.session.delete_session(&source).await.unwrap();
    // 已登记会话的视图是内存日志，这里重开一次以走「读转录 → 拼基线」的真实恢复路径。
    h.session.close_session(&child, None).await.unwrap();
    h.session.open_session(&child, None, None).await.unwrap();
    assert_eq!(ids(&view(&h, &child)), ["msg-2"]);
}

#[tokio::test]
async fn compacted_source_forks_from_the_compact_boundary_and_keeps_the_summary() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    append(&h, &source, "msg-2").await;
    let compacted_uuid = view(&h, &source).messages[0].head().uuid.clone();
    // 走真实的压缩写入：[compact 边界, 摘要] 替换前两条消息，落盘为 `op{kind:"compact"}`。
    let boundary = compact_boundary("compact-boundary-op1");
    let mut summary = message(
        "compact-summary-op1",
        Message::User,
        vec![MessageBlock::Text {
            text: "摘要".to_owned(),
        }],
    );
    summary.conversation_mut().unwrap().synthesized = true;
    h.session
        .replace_message(
            &source,
            MessageRange {
                start: MessageId("msg-1".into()),
                end: MessageId("msg-2".into()),
            },
            vec![boundary, summary],
            None,
        )
        .await
        .unwrap();
    append(&h, &source, "msg-3").await;
    assert_eq!(
        ids(&view(&h, &source)),
        ["compact-boundary-op1", "compact-summary-op1", "msg-3"],
        "压缩后的源会话视图"
    );

    // full=false：从压缩边界开始，摘要与边界消息都在，压缩前的记录不进拷贝。
    let compact_clone = h
        .session
        .fork_session(&source, options(ForkMode::Clone))
        .await
        .unwrap();
    assert_eq!(
        ids(&view(&h, &compact_clone.session_id)),
        ["compact-boundary-op1", "compact-summary-op1", "msg-3"],
        "新会话从压缩边界开始，摘要没丢"
    );
    let compact_text = std::fs::read_to_string(transcript_path(&compact_clone)).unwrap();
    assert!(
        !compact_text.contains(&compacted_uuid),
        "压缩前的原始记录不复制"
    );
    // 版本头之后的第一条记录就是压缩边界 op（init 由登记那一步追加在末尾）：
    // 边界与摘要内联在 `with` 里，读取侧按「文件以 compact op 开头」只追加还原。
    let mut lines = compact_text.lines().skip(1);
    let head = lines.next().unwrap_or_default();
    assert!(
        head.contains("\"subtype\":\"compact\"") && head.contains("compact-boundary-op1"),
        "压缩边界 op 是第一记录：{head}"
    );
    let compact_history = history_uuids(&h, &compact_clone.session_id).await;
    assert!(
        !compact_history.contains(&compacted_uuid),
        "历史视图里也看不到压缩前的记录"
    );

    // full=true：完整历史。源会话重开后恢复的是模型视图（压缩后的消息列表），完整拷贝里的
    // 压缩 op 重放后同样收敛到这份视图，两边因此一致；压缩前的原始记录留在历史视图里。
    h.session.close_session(&source, None).await.unwrap();
    h.session.open_session(&source, None, None).await.unwrap();
    let full_clone = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                full: Some(true),
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ids(&view(&h, &full_clone.session_id)),
        ids(&view(&h, &source)),
        "完整拷贝的视图与源会话一致"
    );
    let full_history = history_uuids(&h, &full_clone.session_id).await;
    assert!(
        full_history.contains(&compacted_uuid),
        "full=true 保留压缩前的原始记录"
    );
}

#[tokio::test]
async fn anchor_truncates_the_forked_context() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    append(&h, &source, "msg-2").await;
    append(&h, &source, "msg-3").await;

    let clone = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                at_anchor: Some(MessageAnchor::MessageId(MessageId("msg-2".into()))),
                full: Some(true),
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ids(&view(&h, &clone.session_id)),
        ["msg-1", "msg-2"],
        "clone 在锚点处截断"
    );
    assert_eq!(ids(&view(&h, &source)), ["msg-1", "msg-2", "msg-3"]);

    let branch = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                at_anchor: Some(MessageAnchor::MessageId(MessageId("msg-2".into()))),
                ..options(ForkMode::Branch)
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ids(&view(&h, &branch.session_id)),
        ["msg-1", "msg-2"],
        "branch 以锚点作为基线边界"
    );
    append(&h, &branch.session_id, "msg-4").await;
    assert_eq!(
        ids(&view(&h, &branch.session_id)),
        ["msg-1", "msg-2", "msg-4"]
    );
}

#[tokio::test]
async fn list_children_returns_forked_sessions() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    let clone = h
        .session
        .fork_session(&source, options(ForkMode::Clone))
        .await
        .unwrap()
        .session_id;
    let branch = h
        .session
        .fork_session(&source, options(ForkMode::Branch))
        .await
        .unwrap()
        .session_id;

    let children = h.session.list_children(&source).await.unwrap();
    let ids: HashSet<String> = children
        .iter()
        .map(|child| child.info.id.as_str().to_owned())
        .collect();
    assert_eq!(
        ids,
        HashSet::from([clone.as_str().to_owned(), branch.as_str().to_owned()])
    );
    let parent = children[0].info.parent_id.as_ref().unwrap();
    assert_eq!(parent, &source, "下级会话记录父会话");

    assert!(
        h.session.list_children(&clone).await.unwrap().is_empty(),
        "没有下级时返回空列表"
    );
}

#[tokio::test]
async fn fork_rejects_unknown_source_missing_anchor_and_empty_conversation() {
    let h = harness();
    let unknown = SessionId::from("33333333-3333-4333-8333-333333333333");
    assert!(matches!(
        h.session
            .fork_session(&unknown, options(ForkMode::Clone))
            .await,
        Err(ForkError::SessionNotFound)
    ));
    assert!(matches!(
        h.session.list_children(&unknown).await,
        Err(ForkError::SessionNotFound)
    ));

    // 从未落盘的会话没有转录：按会话不存在拒绝派生。
    let unmaterialized = create(&h, "22222222-2222-4222-8222-222222222222").await;
    assert!(matches!(
        h.session
            .fork_session(&unmaterialized, options(ForkMode::Clone))
            .await,
        Err(ForkError::SessionNotFound)
    ));

    // 落了盘但没有消息（消息被重置掉）：没有可派生的对话。
    let empty = create(&h, "44444444-4444-4444-8444-444444444444").await;
    append(&h, &empty, "msg-0").await;
    h.session.reset_messages(&empty).await.unwrap();
    assert!(matches!(
        h.session
            .fork_session(&empty, options(ForkMode::Clone))
            .await,
        Err(ForkError::InvalidInput(_))
    ));

    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    assert!(matches!(
        h.session
            .fork_session(
                &source,
                ForkOptions {
                    at_anchor: Some(MessageAnchor::MessageId(MessageId("msg-404".into()))),
                    ..options(ForkMode::Clone)
                }
            )
            .await,
        Err(ForkError::AnchorNotFound)
    ));
}

#[tokio::test]
async fn custom_title_is_registered_for_the_forked_session() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;

    let child = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                custom_title: Some("分叉出来的会话".to_owned()),
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap()
        .session_id;
    let title: Option<MetaValue> = h
        .meta
        .get_session_meta(&child, "session-meta-title", "custom_title")
        .await
        .unwrap();
    assert_eq!(title, Some(MetaValue::from("分叉出来的会话")));
}

#[tokio::test]
async fn an_in_memory_fork_writes_no_transcript_and_copies_the_source_view() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    append(&h, &source, "msg-2").await;

    let outcome = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                disable_persistence: true,
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.mode, ForkMode::Clone);
    assert_eq!(outcome.parent_session_id, source);
    assert_eq!(outcome.copied_records, 2, "内存形态复制两条消息");
    assert!(outcome.path.is_none(), "不落盘分叉没有转录路径");
    // 目标会话既没有主转录，也没有自己的数据目录。
    let project_dir =
        test_config(&h.root).session_project_dir(&h.session.get_cwd(&source).unwrap());
    let project_dir = Path::new(&project_dir);
    assert!(
        !project_dir
            .join(format!("{}.jsonl", outcome.session_id.as_str()))
            .exists()
    );
    assert!(!project_dir.join(outcome.session_id.as_str()).exists());
    assert_eq!(ids(&view(&h, &outcome.session_id)), ["msg-1", "msg-2"]);
    // 源会话不受影响。
    assert_eq!(ids(&view(&h, &source)), ["msg-1", "msg-2"]);
    // 关闭即消失：内存会话没有可从盘上恢复的转录。
    h.session
        .close_session(&outcome.session_id, None)
        .await
        .unwrap();
    assert!(matches!(
        h.session.get_session(&outcome.session_id).await,
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn an_in_memory_fork_rejects_branch_mode() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;

    // 分支形态依赖可共享的持久化基线，内存形态无从表达：拒绝并且不登记。
    assert!(matches!(
        h.session
            .fork_session(
                &source,
                ForkOptions {
                    disable_persistence: true,
                    ..options(ForkMode::Branch)
                }
            )
            .await,
        Err(ForkError::InvalidInput(_))
    ));
    assert_eq!(h.session.active_session_count(), 1);
}

#[tokio::test]
async fn an_in_memory_fork_truncates_at_the_anchor() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;
    append(&h, &source, "msg-2").await;

    let outcome = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                at_anchor: Some(MessageAnchor::MessageId(MessageId("msg-1".into()))),
                disable_persistence: true,
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.copied_records, 1, "锚点之后的消息不进入内存视图");
    assert_eq!(ids(&view(&h, &outcome.session_id)), ["msg-1"]);
}

#[tokio::test]
async fn an_in_memory_subagent_fork_is_closed_with_its_parent() {
    let h = harness();
    let source = create(&h, "11111111-1111-4111-8111-111111111111").await;
    append(&h, &source, "msg-1").await;

    let child = h
        .session
        .fork_session(
            &source,
            ForkOptions {
                agent_id: Some("0a0b1c".to_owned()),
                disable_persistence: true,
                ..options(ForkMode::Clone)
            },
        )
        .await
        .unwrap()
        .session_id;

    assert_eq!(ids(&view(&h, &child)), ["msg-1"]);
    // 子代理形态没有转录落点，父子关系只剩注册表这一份：关闭父会话仍要连带销毁它。
    h.session.close_session(&source, None).await.unwrap();
    assert!(matches!(
        h.session.get_session(&child).await,
        Err(SessionError::NotFound)
    ));
}
