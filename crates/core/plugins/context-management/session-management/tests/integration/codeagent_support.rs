//! 对共享测试支撑件自身的测试：内存转录后端、事件与元数据假件、服务包装与测试配置。
//!
//! 支撑件是后续 `session` / `session-meta` 测试的地基，这里逐条钉住它的公开行为，
//! 让依赖它的测试失败时可以归因于被测代码，而不是假件本身。

use crate::support;

use context_management_contracts::transcript::{EntryTypeExt, UserEntryInputExt, UserMessageExt};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use codeagent_plugin_session_management::codeagent::session::events::SessionEventSink;
use context_management_contracts::BoxFuture;
use context_management_contracts::session::session::{
    SessionCloseReason, SessionClosedPayload, SessionCreatedPayload, SessionRestoreSource,
    SessionStateRestoredPayload,
};
use context_management_contracts::session::session_meta::{SessionMetaApi, SetSessionMetaParams};
use context_management_contracts::session::{MessageBlock, MessageId};
use context_management_contracts::transcript::transcript::{
    DeleteReport, EntryRecord, EntryType, EntryValue, ReadDirection, ReadRange, StoreError,
    TranscriptError, TranscriptMessageInput, TranscriptStoreBackend, UserEntryInput, UserMessage,
};
use support::*;

use context_management_contracts::transcript::transcript::{
    EntryInput, ReadOptions, ReadParams, TranscriptTarget,
};

/// 每个 [`EntryType`] 在磁盘上的 `type` / `subtype` 判别，与契约层 `entry_value` 的写入规则一致。
const DISK_TYPES: &[(EntryType, &str, Option<&str>)] = &[
    (EntryType::TranscriptMessage, "user", None),
    (EntryType::Summary, "summary", None),
    (EntryType::CustomTitle, "custom-title", None),
    (EntryType::AiTitle, "ai-title", None),
    (EntryType::LastPrompt, "last-prompt", None),
    (EntryType::FirstPrompt, "first-prompt", None),
    (EntryType::TaskSummary, "task-summary", None),
    (EntryType::Tag, "tag", None),
    (EntryType::AgentName, "agent-name", None),
    (EntryType::AgentColor, "agent-color", None),
    (EntryType::AgentSetting, "agent-setting", None),
    (EntryType::PrLink, "pr-link", None),
    (
        EntryType::FileHistorySnapshot,
        "file-history-snapshot",
        None,
    ),
    (EntryType::AttributionSnapshot, "attribution-snapshot", None),
    (EntryType::QueueOperation, "queue-operation", None),
    (EntryType::InferenceMetrics, "inference-metrics", None),
    (EntryType::Mode, "mode", None),
    (EntryType::WorktreeState, "worktree-state", None),
    (EntryType::ContentReplacement, "content-replacement", None),
    (EntryType::ThreadGoal, "thread-goal", None),
    (
        EntryType::PendingGoalReplacement,
        "pending-goal-replacement",
        None,
    ),
    (EntryType::SessionMetadata, "session-metadata", None),
    (
        EntryType::SessionTokensAccumulated,
        "session-tokens-accumulated",
        None,
    ),
    (EntryType::RevertBoundary, "system", Some("revert_boundary")),
    (
        EntryType::CompactBoundary,
        "system",
        Some("compact_boundary"),
    ),
    (EntryType::LegacyProgress, "progress", None),
    (
        EntryType::MetadataChanged,
        "system",
        Some("metadata_changed"),
    ),
    (EntryType::SessionInit, "system", Some("init")),
];

/// 支撑件后端在返回 future 之前就完成全部工作，直接阻塞取值。
fn resolve<T>(future: BoxFuture<'_, T>) -> T {
    futures_executor::block_on(future)
}

/// `EntryInput::TranscriptMessage` 的内层输入：HEAD 写入形态，链字段仍在 `chain` 子对象里，
/// 其余可选字段为 `null`。
fn user_input(chain: ChainEntryInput, text: &str) -> TranscriptMessageInput {
    TranscriptMessageInput::User(UserEntryInput::new(
        chain,
        Default::default(),
        UserMessage::from_blocks(
            MessageId::default(),
            &[MessageBlock::Text {
                text: text.to_owned(),
            }],
            false,
        ),
        false,
    ))
}

/// `EntryInput::TranscriptMessage` 落到后端时的 JSON。`EntryInput` 本身不可序列化，
/// 契约层序列化的就是内层输入（磁盘 `type` 已在其中）。
fn entry(chain: &ChainEntryInput, text: &str) -> EntryValue {
    serde_json::to_value(user_input(chain.clone(), text)).unwrap()
}

fn chain_input(timestamp: &str) -> ChainEntryInput {
    ChainEntryInput {
        uuid: None,
        timestamp: timestamp.into(),
        is_sidechain: false,
        cwd: "/w".into(),
        user_type: "external".into(),
        version: "1".into(),
    }
}

/// 读取形态的最小外部条目：链字段在顶层，没有 `parent_uuid`。
fn disk_entry(index: usize, kind: &str, text: &str) -> EntryValue {
    serde_json::json!({
        "type": kind,
        "uuid": format!("u{index}"),
        "timestamp": "t",
        "cwd": "/w",
        "message": {"content": [{"type": "text", "text": text}]},
    })
}

fn seeded_backend(session_id: &str, count: usize) -> InMemoryBackend {
    let backend = InMemoryBackend::new();
    let entries = (1..=count)
        .map(|index| disk_entry(index, "user", &format!("m{index}")))
        .collect();
    backend.seed(&SessionId::from(session_id), entries);
    backend
}

fn revisions(records: &[EntryRecord]) -> Vec<u64> {
    records.iter().map(|record| record.revision).collect()
}

fn revisions_of(backend: &InMemoryBackend, session_id: &str, params: &ReadParams) -> Vec<u64> {
    let target = TranscriptTarget::Session(SessionId::from(session_id));
    revisions(&resolve(backend.read_events(&target, params)).unwrap())
}

fn keep_dead_branches() -> ReadParams {
    ReadParams {
        opts: ReadOptions {
            keep_dead_branches: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn backend_lifts_chain_fields_and_replays_op_entries() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    resolve(backend.create_transcripts(&sid, Path::new("."), None)).unwrap();
    let chain = |ts: &str| ChainEntryInput {
        uuid: None,
        timestamp: ts.into(),
        is_sidechain: false,
        cwd: "/w".into(),
        user_type: "external".into(),
        version: "1".into(),
    };
    resolve(backend.append_entry(
        &sid,
        serde_json::to_value(entry(&chain("t1"), "m1")).unwrap(),
        None,
        None,
    ))
    .unwrap();
    resolve(backend.append_entry(
        &sid,
        serde_json::to_value(entry(&chain("t2"), "m2")).unwrap(),
        None,
        None,
    ))
    .unwrap();
    // 操作条目：删掉 m2，视图里只剩 m1。
    let m2 = backend.entries(&sid)[1]["uuid"]
        .as_str()
        .unwrap()
        .to_owned();
    let delete = serde_json::json!({
        "chain": chain("t3"),
        "type": "operation",
        "subtype": "delete",
        "from": m2,
        "to": m2,
    });
    resolve(backend.append_entry(&sid, delete, None, None)).unwrap();
    let reach = resolve(backend.read_events(
        &TranscriptTarget::Session(sid.clone()),
        &ReadParams::default(),
    ))
    .unwrap();
    assert_eq!(reach.len(), 1); // 只剩 m1
    let all = resolve(backend.read_events(
        &TranscriptTarget::Session(sid.clone()),
        &ReadParams {
            opts: ReadOptions {
                keep_dead_branches: true,
                ..Default::default()
            },
            ..Default::default()
        },
    ))
    .unwrap();
    // 历史视图：内容条目原样返回（m1、m2），op 本身不出现。
    assert_eq!(all.len(), 2);
    assert_eq!(
        resolve(backend.list_transcripts(None)).unwrap()[0].message_count,
        1
    );
}

#[test]
fn append_lifts_chain_fields_and_links_each_entry_to_the_chain_tail() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    resolve(backend.create_transcripts(&sid, Path::new("."), None)).unwrap();

    let first =
        resolve(backend.append_entry(&sid, entry(&chain_input("t1"), "m1"), None, None)).unwrap();
    let given = ChainEntryInput {
        uuid: Some("given-uuid".into()),
        ..chain_input("t2")
    };
    let second = resolve(backend.append_entry(&sid, entry(&given, "m2"), None, None)).unwrap();

    let entries = backend.entries(&sid);
    assert_eq!(entries.len(), 2);
    // 链字段抬到顶层，`chain` 子对象不再保留。
    assert!(entries[0].get("chain").is_none());
    assert_eq!(entries[0]["timestamp"], "t1");
    assert_eq!(entries[0]["cwd"], "/w");
    assert_eq!(entries[0]["userType"], "external");
    assert_eq!(entries[0]["session_id"], "s");
    assert_eq!(entries[0]["type"], "user");
    assert_eq!(entries[0]["message"]["content"], "m1");
    // 缺省 uuid 生成 v4，调用方给出的 uuid 原样保留，回执带回实际采用的 uuid。
    assert_eq!(first.uuid, entries[0]["uuid"].as_str().unwrap());
    assert!(uuid::Uuid::parse_str(&first.uuid).is_ok_and(|uuid| uuid.get_version_num() == 4));
    assert_eq!(second.uuid, "given-uuid");
    assert_eq!(entries[1]["uuid"], "given-uuid");
    // v2 不再写父链字段：顺序由文件顺序决定。
    assert!(entries[0].get("parent_uuid").is_none());
    assert!(entries[1].get("parent_uuid").is_none());
    assert_eq!(
        (first.entry_seq, first.revision, first.receipt_id.as_str()),
        (1, 1, "s:1")
    );
    assert_eq!(
        (
            second.entry_seq,
            second.revision,
            second.receipt_id.as_str()
        ),
        (2, 2, "s:2")
    );
}

#[test]
fn unregistered_sessions_are_unavailable_for_append_read_and_flush() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("ghost");
    let params = ReadParams::default();

    assert!(matches!(
        resolve(backend.append_entry(&sid, entry(&chain_input("t"), "m"), None, None)),
        Err(TranscriptError::BackendUnavailable { session_id }) if session_id == "ghost"
    ));
    assert!(matches!(
        resolve(backend.read_events(&TranscriptTarget::Session(sid.clone()), &params)),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
    assert!(matches!(
        resolve(backend.flush(&sid)),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
    assert!(backend.entries(&sid).is_empty());
    assert!(backend.created().is_empty());
}

#[test]
fn create_transcripts_registers_the_session_and_reuses_an_existing_transcript() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    resolve(backend.create_transcripts(&sid, Path::new("."), None)).unwrap();
    assert_eq!(backend.created(), [SessionId::from("s")]);

    let target = TranscriptTarget::Session(sid.clone());
    let params = ReadParams::default();
    // 已登记但尚无条目：成功返回空历史，而不是 BackendUnavailable。
    assert!(
        resolve(backend.read_events(&target, &params))
            .unwrap()
            .is_empty()
    );

    backend.seed(&sid, vec![disk_entry(1, "user", "kept")]);
    resolve(backend.create_transcripts(&sid, Path::new("."), None)).unwrap();
    assert_eq!(backend.entries(&sid).len(), 1);
    assert_eq!(backend.created(), [sid.clone(), sid]);
}

#[test]
fn create_transcripts_reports_forced_failure_without_registering_the_session() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    backend.fail_create(true);

    let error = resolve(backend.create_transcripts(&sid, Path::new("."), None)).unwrap_err();
    assert!(matches!(
        error,
        TranscriptError::IoError { session_id, .. } if session_id == "s"
    ));
    assert!(backend.created().is_empty());
    assert!(matches!(
        resolve(backend.read_events(
            &TranscriptTarget::Session(sid.clone()),
            &ReadParams::default()
        )),
        Err(TranscriptError::BackendUnavailable { .. })
    ));

    backend.fail_create(false);
    resolve(backend.create_transcripts(&sid, Path::new("."), None)).unwrap();
    assert_eq!(backend.created(), [sid]);
}

#[test]
fn flush_records_each_session_in_call_order() {
    let backend = InMemoryBackend::new();
    let first = SessionId::from("first");
    let second = SessionId::from("second");
    resolve(backend.create_transcripts(&first, Path::new("."), None)).unwrap();
    resolve(backend.create_transcripts(&second, Path::new("."), None)).unwrap();

    resolve(backend.flush(&first)).unwrap();
    resolve(backend.flush(&second)).unwrap();
    resolve(backend.flush(&first)).unwrap();
    assert_eq!(
        backend.flushed(),
        [first.clone(), second.clone(), first.clone()]
    );
}

#[test]
fn seed_replaces_the_entries_and_registers_the_session_with_consecutive_revisions() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("seeded");
    assert!(matches!(
        resolve(backend.read_events(
            &TranscriptTarget::Session(sid.clone()),
            &ReadParams::default()
        )),
        Err(TranscriptError::BackendUnavailable { .. })
    ));

    backend.seed(
        &sid,
        vec![
            disk_entry(1, "user", "one"),
            disk_entry(2, "assistant", "two"),
        ],
    );
    let records = resolve(backend.read_events(
        &TranscriptTarget::Session(sid.clone()),
        &ReadParams::default(),
    ))
    .unwrap();
    assert_eq!(revisions(&records), [1, 2]);
    assert_eq!(records[1].entry, disk_entry(2, "assistant", "two"));
    assert_eq!(records[1].operation_id, None);
    // seed 直接写入已有转录，不算一次 create_transcripts。
    assert!(backend.created().is_empty());

    // 再次 seed 以给定条目为准，不在旧条目之后追加。
    backend.seed(&sid, vec![disk_entry(3, "user", "three")]);
    assert_eq!(backend.entries(&sid), [disk_entry(3, "user", "three")]);
    assert_eq!(
        revisions_of(&backend, "seeded", &ReadParams::default()),
        [1]
    );
}

#[test]
fn read_events_honours_the_revision_range_bounds() {
    let backend = seeded_backend("s", 4);
    let params = |from: u64, to: Option<u64>| ReadParams {
        range: ReadRange {
            from,
            to,
            limit: None,
        },
        ..Default::default()
    };

    assert_eq!(revisions_of(&backend, "s", &params(0, None)), [1, 2, 3, 4]);
    assert_eq!(revisions_of(&backend, "s", &params(2, Some(3))), [2, 3]);
    assert_eq!(revisions_of(&backend, "s", &params(2, None)), [2, 3, 4]);
    // 上界超出当前修订时截到当前修订；无效区间返回空列表。
    assert_eq!(
        revisions_of(&backend, "s", &params(1, Some(99))),
        [1, 2, 3, 4]
    );
    assert!(revisions_of(&backend, "s", &params(3, Some(2))).is_empty());
    assert!(revisions_of(&backend, "s", &params(9, None)).is_empty());
}

#[test]
fn limit_keeps_the_first_or_last_records_but_always_returns_them_ascending() {
    let backend = seeded_backend("s", 4);
    let params = |limit: Option<u32>, direction: ReadDirection, range: ReadRange| ReadParams {
        limit,
        direction,
        range,
        ..Default::default()
    };
    let everything = ReadRange::default();

    assert_eq!(
        revisions_of(
            &backend,
            "s",
            &params(Some(2), ReadDirection::Forward, everything.clone())
        ),
        [1, 2]
    );
    assert_eq!(
        revisions_of(
            &backend,
            "s",
            &params(Some(2), ReadDirection::Backward, everything.clone())
        ),
        [3, 4]
    );
    // 倒读只在区间范围内截取：区间 [2, 3] 取最后 1 条。
    let window = ReadRange {
        from: 2,
        to: Some(3),
        limit: None,
    };
    assert_eq!(
        revisions_of(
            &backend,
            "s",
            &params(Some(1), ReadDirection::Backward, window.clone())
        ),
        [3]
    );
    assert_eq!(
        revisions_of(
            &backend,
            "s",
            &params(Some(1), ReadDirection::Forward, window)
        ),
        [2]
    );
    assert_eq!(
        revisions_of(
            &backend,
            "s",
            &params(Some(99), ReadDirection::Backward, everything.clone())
        ),
        [1, 2, 3, 4]
    );
    // `range.limit` 同样是条数上限，同样受 direction 决定截取哪一端。
    let range_limit = ReadRange {
        limit: Some(3),
        ..everything
    };
    assert_eq!(
        revisions_of(
            &backend,
            "s",
            &params(None, ReadDirection::Backward, range_limit)
        ),
        [2, 3, 4]
    );
}

#[test]
fn select_matches_each_entry_type_by_its_disk_type_and_subtype() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    let mut entries = DISK_TYPES
        .iter()
        .enumerate()
        .map(|(index, &(_, kind, subtype))| {
            let mut entry = serde_json::json!({"type": kind, "uuid": format!("u{index}")});
            if let Some(subtype) = subtype {
                entry["subtype"] = subtype.into();
            }
            entry
        })
        .collect::<Vec<_>>();
    // 旧回退边界必须带锚点，且锚点得是视图里的内容条目：没有锚点在 v2 重放里等价于
    // 「清空前缀」，锚点不在视图里则该边界被跳过。指向前面最近的内容条目等价于
    // 「什么都没回退」，本用例才只考察磁盘类型判别。
    for index in 1..entries.len() {
        if entries[index]["subtype"] != "revert_boundary" {
            continue;
        }
        let anchor = (0..index).rev().find_map(|candidate| {
            let kind = entries[candidate]["type"].as_str()?;
            matches!(kind, "user" | "assistant" | "attachment")
                .then(|| entries[candidate]["uuid"].clone())
        });
        if let Some(anchor) = anchor {
            entries[index]["parentUuid"] = anchor;
        }
    }
    backend.seed(&sid, entries);

    // 每个变体恰好命中磁盘判别对应的那一条，其余条目都不命中。
    for (index, &(entry_type, ..)) in DISK_TYPES.iter().enumerate() {
        let params = ReadParams {
            select: Some(vec![entry_type]),
            ..Default::default()
        };
        assert_eq!(
            revisions_of(&backend, "s", &params),
            [index as u64 + 1],
            "{entry_type:?}"
        );
    }
}

/// 操作条目不属于消息、也不进入 `select` 的消息类别，但磁盘判别必须认得它。
#[test]
fn operation_entries_have_their_own_disk_type() {
    assert_eq!(
        EntryType::from_disk("operation", None),
        Some(EntryType::Operation)
    );
    assert_eq!(EntryType::Operation.disk_tag(), Some(("operation", None)));
}

#[test]
fn transcript_message_select_covers_every_message_disk_type_but_not_boundaries() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    backend.seed(
        &sid,
        vec![
            serde_json::json!({"type":"user","uuid":"u","message":{"content":[]}}),
            serde_json::json!({"type":"assistant","uuid":"a","message":{"content":[]}}),
            // 工具结果是 `type=user` 加 `tool_result` 块，不再有顶层 `type=tool`。
            serde_json::json!({"type":"user","uuid":"t0","message":{"content":[{"type":"tool_result","tool_use_id":"c","content":"ok"}]}}),
            serde_json::json!({"type":"system","subtype":null,"uuid":"s","message":{"content":[]}}),
            serde_json::json!({"type":"attachment","uuid":"t","subtype":"date_change","content":"2026-12-08"}),
            serde_json::json!({"type":"extension","uuid":"e","subtype":"skill_listing","content":"skills"}),
            // 旧回退边界带锚点（指向最后一条消息）：不回退任何条目，边界自己留在视图里。
            serde_json::json!({"type":"system","subtype":"revert_boundary","uuid":"b","parentUuid":"e"}),
        ],
    );
    let params = ReadParams {
        select: Some(vec![EntryType::TranscriptMessage]),
        ..Default::default()
    };
    assert_eq!(revisions_of(&backend, "s", &params), [1, 2, 3, 4, 5, 6]);
}

#[test]
fn list_transcripts_summarizes_the_live_chain_and_reports_touched_times() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    let entries = vec![
        // init 条目：独立的 `type=system` / `subtype=init` 记录，投影为 Init，不是消息。
        serde_json::json!({"type":"system","subtype":"init","uuid":"i","cwd":"/w"}),
        serde_json::json!({"type":"user","uuid":"u","message":{"content":[{"type":"image","value":{"source":"a"}},{"type":"text","text":"hello"}]}}),
        serde_json::json!({"type":"assistant","uuid":"a","message":{"content":[{"type":"text","text":"hi"}]}}),
        // 旧回退边界带锚点（指向助手消息）：只回退锚点之后的条目，前缀保留。
        serde_json::json!({"type":"system","subtype":"revert_boundary","uuid":"b","parentUuid":"a"}),
        serde_json::json!({"type":"custom-title","uuid":"c","customTitle":"x"}),
        // isMeta 的普通消息可以投影为 Message，但不计入消息数。
        serde_json::json!({"type":"user","isMeta":true,"uuid":"meta","message":{"content":[{"type":"text","text":"/clear"}]}}),
    ];
    backend.seed(&sid, entries.clone());
    backend.touch(&sid, 42);
    let untouched = SessionId::from("empty");
    resolve(backend.create_transcripts(&untouched, Path::new("."), None)).unwrap();

    let summaries = resolve(backend.list_transcripts(None)).unwrap();
    // 按 updated_at 升序排列，相同时按会话 ID 排序；新建转录带创建时刻的修改时间，
    // 因此 touched 到 42 的会话排在前面。
    let ids: Vec<&str> = summaries
        .iter()
        .map(|summary| summary.session_id.as_str())
        .collect();
    assert_eq!(ids, ["s", "empty"]);
    let bare = &summaries[1];
    assert_eq!(
        (bare.file_size, bare.message_count, bare.created_at),
        (0, 0, 0)
    );
    assert!(
        bare.updated_at > 42,
        "新建空转录的修改时间是创建时刻：{}",
        bare.updated_at
    );
    assert_eq!(bare.first_prompt, None);

    // file_size 是全部条目（含死分支）的序列化字节和；消息数与首条 prompt 只看当前链上可达的条目。
    let expected_size: u64 = entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len() as u64)
        .sum();
    let live = &summaries[0];
    assert_eq!(live.session_id, sid);
    assert_eq!(live.file_size, expected_size);
    assert_eq!(live.message_count, 2);
    assert_eq!(live.first_prompt.as_deref(), Some("hello"));
    assert_eq!((live.created_at, live.updated_at), (0, 42));

    assert_eq!(
        resolve(backend.list_transcripts(Some(1)))
            .unwrap()
            .iter()
            .map(|summary| summary.session_id.as_str())
            .collect::<Vec<_>>(),
        ["s"]
    );
}

#[test]
fn list_transcripts_pins_created_at_to_the_first_write() {
    let backend = InMemoryBackend::new();
    // 首次写入（seed 或 append_entry）之前已经 touch：created_at 取当时的 updated_at 快照。
    let seeded = SessionId::from("seeded");
    backend.touch(&seeded, 7);
    backend.seed(&seeded, vec![disk_entry(1, "user", "seeded")]);
    let appended = SessionId::from("appended");
    backend.touch(&appended, 7);
    resolve(backend.append_entry(&appended, entry(&chain_input("t"), "appended"), None, None))
        .unwrap();
    // 之后的 touch 只移动 updated_at，首次写入时的快照不再变化。
    backend.touch(&seeded, 9);
    // 首次写入之前没有 touch：快照为 0。
    let cold = SessionId::from("cold");
    backend.seed(&cold, vec![disk_entry(1, "user", "cold")]);
    // 空 seed 不写入条目，不算首次写入。
    let late = SessionId::from("late");
    backend.touch(&late, 3);
    backend.seed(&late, vec![]);
    backend.touch(&late, 5);
    backend.seed(&late, vec![disk_entry(1, "user", "late")]);

    let times = |session_id: &str| {
        let summaries = resolve(backend.list_transcripts(None)).unwrap();
        let summary = summaries
            .iter()
            .find(|summary| summary.session_id.as_str() == session_id)
            .unwrap();
        (summary.created_at, summary.updated_at)
    };
    assert_eq!(times("seeded"), (7, 9));
    assert_eq!(times("appended"), (7, 7));
    assert_eq!(times("cold"), (0, 0));
    assert_eq!(times("late"), (5, 5));
}

#[test]
fn delete_transcript_removes_the_session_and_reports_whether_it_existed() {
    let backend = InMemoryBackend::new();
    let sid = SessionId::from("s");
    backend.seed(&sid, vec![disk_entry(1, "user", "m")]);

    let report = resolve(backend.delete_transcript(&sid, true)).unwrap();
    assert_eq!(
        (
            report.session_id.as_str(),
            report.unflushed_count,
            report.file_removed,
            report.awaited
        ),
        ("s", 0, Some(true), true)
    );
    assert!(backend.entries(&sid).is_empty());
    assert!(matches!(
        resolve(backend.read_events(
            &TranscriptTarget::Session(sid.clone()),
            &ReadParams::default()
        )),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
    assert!(resolve(backend.list_transcripts(None)).unwrap().is_empty());

    // 不存在的会话：等待删除时确认“未移除”，不等待时结果未知。
    let ghost = SessionId::from("ghost");
    let awaited: DeleteReport = resolve(backend.delete_transcript(&ghost, true)).unwrap();
    assert_eq!((awaited.file_removed, awaited.awaited), (Some(false), true));
    let accepted = resolve(backend.delete_transcript(&ghost, false)).unwrap();
    assert_eq!((accepted.file_removed, accepted.awaited), (None, false));
}

#[test]
fn reachable_entries_keep_every_content_entry_and_put_metadata_last() {
    let backend = InMemoryBackend::new();
    // v2 没有父链：内容条目按文件序全部进视图，元数据条目接在消息之后。
    backend.seed(
        &SessionId::from("foreign"),
        vec![
            serde_json::json!({"type":"user","uuid":"u1","message":{"content":"hi"}}),
            serde_json::json!({"type":"custom-title","customTitle":"x"}),
            serde_json::json!({"type":"assistant","uuid":"u2","message":{"content":[{"type":"text","text":"hello"}]}}),
        ],
    );
    assert_eq!(
        revisions_of(&backend, "foreign", &ReadParams::default()),
        [1, 3, 2]
    );

    // 侧链条目同样按文件序进入视图（是否为侧链由调用方按 `is_sidechain` 判断）。
    backend.seed(
        &SessionId::from("branched"),
        vec![
            serde_json::json!({"type":"user","uuid":"m1","message":{"content":"q"}}),
            serde_json::json!({"type":"assistant","uuid":"m2","parent_uuid":"m1","message":{"content":"a"}}),
            serde_json::json!({"type":"assistant","uuid":"sub","is_sidechain":true,"parent_uuid":"m1","message":{"content":"side"}}),
        ],
    );
    assert_eq!(
        revisions_of(&backend, "branched", &ReadParams::default()),
        [1, 2, 3]
    );
    assert_eq!(
        revisions_of(&backend, "branched", &keep_dead_branches()),
        [1, 2, 3]
    );

    // 尾部侧链同样保留。
    backend.seed(
        &SessionId::from("tailed"),
        vec![
            serde_json::json!({"type":"user","uuid":"m","message":{"content":"q"}}),
            serde_json::json!({"type":"assistant","uuid":"sub","is_sidechain":true,"parent_uuid":"m","message":{"content":"side"}}),
        ],
    );
    assert_eq!(
        revisions_of(&backend, "tailed", &ReadParams::default()),
        [1, 2]
    );
}

#[test]
fn meta_service_shares_one_store_with_its_fake() {
    let (service, fake) = meta_service();
    let sid = SessionId::from("s");
    assert_eq!(
        resolve(service.api.get_session_meta(&sid, "session-archive", "tag")).unwrap(),
        None
    );
    assert!(
        resolve(service.api.get_session_metas(&sid))
            .unwrap()
            .is_empty()
    );

    let receipt = resolve(service.api.set_session_meta(SetSessionMetaParams {
        session_id: sid.clone(),
        plugin_name: "session-archive".to_owned(),
        name: "tag".to_owned(),
        value: serde_json::json!("archived"),
        operation_id: None,
        expected_revision: None,
        expected_metadata_projection_revision: None,
    }))
    .unwrap();
    assert_eq!(receipt.changed_entries.len(), 1);
    assert_eq!(
        resolve(fake.get_session_meta(&sid, "session-archive", "tag")).unwrap(),
        Some(serde_json::json!("archived"))
    );

    let other = SessionId::from("other");
    fake.insert_with_plugin(
        &other,
        "session-meta-title",
        "custom_title",
        serde_json::json!("Fix login"),
    );
    assert_eq!(
        resolve(service.api.get_session_metas(&other)).unwrap(),
        HashMap::from([(
            ("session-meta-title".to_owned(), "custom_title".to_owned()),
            serde_json::json!("Fix login")
        )])
    );

    resolve(service.api.delete_session_meta(&sid)).unwrap();
    assert_eq!(
        resolve(fake.get_session_meta(&sid, "session-archive", "tag")).unwrap(),
        None
    );
    assert_eq!(
        resolve(fake.get_session_meta(&other, "session-meta-title", "custom_title")).unwrap(),
        Some(serde_json::json!("Fix login"))
    );
}

#[test]
fn recording_sink_records_events_in_order_and_drops_them_when_failing() {
    // 两个返回 Future 的出口立即就绪；同步测试里直接轮询取值，不丢弃 Future。
    fn settle(future: context_management_contracts::BoxFuture<'_, ()>) {
        let mut future = future;
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(()) => {}
            std::task::Poll::Pending => panic!("recording sink futures must settle immediately"),
        }
    }
    let sink = RecordingEventSink {
        events: Arc::default(),
        fail: Arc::default(),
    };
    // 契约要求订阅方可作为 trait 对象共享：RecordingEventSink 必须 Send + Sync。
    let _: Arc<dyn SessionEventSink> = Arc::new(sink.clone());

    let s = SessionId::from("s");
    settle(sink.created(
        &s,
        SessionCreatedPayload {
            cwd: PathBuf::from("/w"),
            params: Default::default(),
            parent_session_id: None,
            parent_type: Default::default(),
        },
    ));
    settle(sink.state_restored(
        &s,
        SessionStateRestoredPayload {
            source: SessionRestoreSource::Open,
            cwd: Default::default(),
            created_at: None,
            parent_session_id: None,
            parent_type: None,
        },
    ));
    sink.closed(
        &SessionId::from("old"),
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    );
    {
        let events = sink.events.lock().unwrap();
        assert!(matches!(
            events.as_slice(),
            [
                RecordedEvent::Created(created_session, created),
                RecordedEvent::StateRestored(restored_session, restored),
                RecordedEvent::Closed(closed_session, closed)
            ]
            if created_session.as_str() == "s"
                && created.cwd == Path::new("/w")
                && restored_session.as_str() == "s"
                && restored.source == SessionRestoreSource::Open
                && closed_session.as_str() == "old"
        ));
    }

    // 订阅方失败：只丢弃事件，不向发布方外溢。
    sink.fail.store(true, Ordering::SeqCst);
    sink.closed(
        &SessionId::from("ignored"),
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    );
    assert_eq!(sink.events.lock().unwrap().len(), 3);
}

#[test]
fn transcript_service_routes_to_the_backend_under_the_jsonl_kind() {
    let backend = InMemoryBackend::new();
    let service = transcript_service(&backend);
    let sid = SessionId::from("routed");

    resolve(service.api.create_transcripts(&sid, Path::new("."), None)).unwrap();
    assert_eq!(backend.created(), [SessionId::from("routed")]);
    assert!(
        resolve(service.api.read_events(
            &TranscriptTarget::Session(sid.clone()),
            &ReadParams::default()
        ))
        .unwrap()
        .is_empty()
    );

    // 经契约层写入：契约层交出 HEAD 写入形态，由后端抬平成读取形态。
    let input = EntryInput::TranscriptMessage(Box::new(user_input(chain_input("t1"), "m1")));
    let receipt = resolve(service.api.append_entry(&sid, input, None, None)).unwrap();
    let stored = backend.entries(&sid);
    assert_eq!(stored.len(), 1);
    assert!(stored[0].get("chain").is_none());
    assert_eq!(stored[0]["type"], "user");
    assert_eq!(stored[0]["timestamp"], "t1");
    assert_eq!(stored[0]["message"]["role"], "user");
    assert_eq!(stored[0]["message"]["content"], "m1");
    assert_eq!(receipt.uuid, stored[0]["uuid"].as_str().unwrap());
    assert_eq!(
        (receipt.revision, receipt.receipt_id.as_str()),
        (1, "routed:1")
    );

    // 同类后端重复注册被拒绝：支撑件以 `jsonl` 类别登记。
    assert!(matches!(
        service.api.register_store(Box::new(InMemoryBackend::new())),
        Err(StoreError::AlreadyRegistered { backend_kind }) if backend_kind == "jsonl"
    ));
}

#[test]
fn test_config_points_at_the_given_directory() {
    let config = test_config(Path::new("/cfg"));
    assert_eq!(config.config_home, Path::new("/cfg"));
    assert_eq!(config.brand, "codeagent");
}
