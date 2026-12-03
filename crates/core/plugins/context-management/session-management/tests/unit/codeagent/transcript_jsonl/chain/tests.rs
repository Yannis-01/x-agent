use super::*;
use context_management_contracts::session_management::session::transcript::transcript::TranscriptError;
use serde_json::{Value, json};
use std::collections::HashMap;

/// 字面量 ISO 时间戳（递增），不需要从毫秒格式化。
const TS0: &str = "2026-01-01T00:00:00Z";
const TS1: &str = "2026-01-01T00:00:01Z";
const TS2: &str = "2026-01-01T00:00:02Z";
const TS3: &str = "2026-01-01T00:00:03Z";
const TS4: &str = "2026-01-01T00:00:04Z";
const TS5: &str = "2026-01-01T00:00:05Z";
/// 比所有消息都晚的时间戳（progress 尾巴）。
const TS9: &str = "2026-01-01T00:00:08Z";
/// 写侧兜底时间戳。
const FALLBACK: &str = "2026-01-01T00:00:09Z";

// ---------- 辅助 ----------

fn record(revision: Revision, entry: EntryValue) -> EntryRecord {
    let created_at = entry_timestamp_millis(&entry).unwrap_or(0);
    EntryRecord {
        revision,
        entry,
        operation_id: None,
        created_at,
    }
}

/// assistant 消息；不带 `message.id`（不是并行块成员）。
fn msg(uuid: &str, parent: Option<&str>, ts: &str, content: &str) -> EntryRecord {
    record(
        0,
        json!({
            "type": "assistant",
            "uuid": uuid,
            "parentUuid": parent,
            "timestamp": ts,
            "message": {"role": "assistant", "content": content},
        }),
    )
}

/// user 消息（普通提示词）；不带 `message.id`、不带 `toolUseResult`。
fn user_msg(uuid: &str, parent: Option<&str>, ts: &str, content: &str) -> EntryRecord {
    record(
        0,
        json!({
            "type": "user",
            "uuid": uuid,
            "parentUuid": parent,
            "timestamp": ts,
            "message": {"role": "user", "content": content},
        }),
    )
}

/// user 型工具结果：`toolUseResult` 非 null。
fn tool_result(uuid: &str, parent: Option<&str>, ts: &str, content: &str) -> EntryRecord {
    let mut entry = user_msg(uuid, parent, ts, content);
    entry.entry["toolUseResult"] = json!({"stdout": content});
    entry
}

/// 带指定 `subtype` 的 system 边界条目。
fn boundary(uuid: &str, subtype: &str, parent: Option<&str>, ts: &str) -> EntryRecord {
    record(
        0,
        json!({
            "type": "system",
            "subtype": subtype,
            "uuid": uuid,
            "parentUuid": parent,
            "timestamp": ts,
            "content": subtype,
        }),
    )
}

fn revert_boundary(uuid: &str, parent: Option<&str>, ts: &str) -> EntryRecord {
    boundary(uuid, "revert_boundary", parent, ts)
}

/// CompactBoundary：`parentUuid` 恒 null，`logicalParentUuid` 指向压缩前链尾。
fn compact_boundary(uuid: &str, logical: Option<&str>, ts: &str) -> EntryRecord {
    record(
        0,
        json!({
            "type": "system",
            "subtype": "compact_boundary",
            "uuid": uuid,
            "parentUuid": null,
            "logicalParentUuid": logical,
            "timestamp": ts,
        }),
    )
}

fn progress(uuid: &str, parent: Option<&str>, ts: &str) -> EntryRecord {
    record(
        0,
        json!({
            "type": "progress",
            "uuid": uuid,
            "parentUuid": parent,
            "timestamp": ts,
            "progress": {"type": "spinner"},
        }),
    )
}

fn summary(leaf: &str) -> EntryRecord {
    record(
        0,
        json!({"type": "summary", "leafUuid": leaf, "summary": "s"}),
    )
}

fn file_history_snapshot(message_id: &str) -> EntryRecord {
    record(
        0,
        json!({"type": "file-history-snapshot", "messageId": message_id, "snapshot": {}}),
    )
}

/// 按文件序把修订号设为下标。
fn numbered(records: Vec<EntryRecord>) -> Vec<EntryRecord> {
    records
        .into_iter()
        .enumerate()
        .map(|(index, mut record)| {
            record.revision = index as Revision;
            record
        })
        .collect()
}

fn opts(tune: impl FnOnce(&mut ReadOptions)) -> ReadOptions {
    let mut opts = ReadOptions::default();
    tune(&mut opts);
    opts
}

/// 视图下标 → 标签：链条目用 uuid，非链条目用 `<type>`。
fn label(record: &EntryRecord) -> String {
    record.entry["uuid"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("<{}>", record.entry["type"].as_str().unwrap_or("?")))
}

/// 默认读选项下的可达视图，按标签列出。
fn view_of(records: &[EntryRecord]) -> Vec<String> {
    view_with(records, ReadOptions::default())
}

fn view_with(records: &[EntryRecord], opts: ReadOptions) -> Vec<String> {
    reachable_view(records, &opts)
        .into_iter()
        .map(|index| label(&records[index]))
        .collect()
}

fn state_with(cursor: Option<&str>) -> ChainState {
    ChainState {
        cursor: cursor.map(str::to_owned),
        ..ChainState::default()
    }
}

fn run(state: &mut ChainState, entry: EntryValue, new_uuid: &str) -> ChainOutcome {
    assign_chain(state, entry, new_uuid.to_owned(), FALLBACK).expect("entry is an object")
}

/// 取出 `Write` 的条目；`Duplicate` 视为失败。
fn written(outcome: ChainOutcome) -> EntryValue {
    match outcome {
        ChainOutcome::Write(entry) => entry,
        ChainOutcome::Duplicate(revision) => panic!("unexpected Duplicate({revision})"),
    }
}

fn message_body(content: &str) -> Value {
    json!({"role": "assistant", "content": content})
}

// ---------- 写侧：assign_chain ----------

#[test]
fn assign_chain_sets_parent_to_cursor_and_advances() {
    let mut state = ChainState::default();
    let first = json!({
        "type": "assistant",
        "uuid": "u-0",
        "timestamp": TS0,
        "message": message_body("hi"),
    });
    let entry = written(run(&mut state, first, "unused"));
    // 空 state：parentUuid 缺省（null）。
    assert_eq!(entry["parentUuid"], Value::Null);
    assert_eq!(entry["uuid"], "u-0");
    assert_eq!(state.cursor.as_deref(), Some("u-0"));

    let second = json!({
        "type": "assistant",
        "uuid": "u-1",
        "timestamp": TS1,
        "message": message_body("there"),
    });
    let entry = written(run(&mut state, second, "unused"));
    assert_eq!(entry["parentUuid"], "u-0");
    assert_eq!(state.cursor.as_deref(), Some("u-1"));
    assert!(state.recorded.is_empty(), "recorded 由调用方维护");

    // isSidechain 不做特殊处理：赋值与推进只取决于传入的 state（调用方以 agent 自己的
    // ChainState 路由，主链游标因此不受影响）。
    let sidechain = json!({
        "type": "assistant",
        "uuid": "s-1",
        "timestamp": TS2,
        "isSidechain": true,
        "agentId": "a1",
        "message": message_body("sub"),
    });
    let entry = written(run(&mut state, sidechain, "unused"));
    assert_eq!(entry["parentUuid"], "u-1");
    assert_eq!(state.cursor.as_deref(), Some("s-1"));
}

#[test]
fn assign_chain_compact_boundary_nulls_parent_and_sets_logical() {
    let mut state = state_with(Some("u-0"));
    let compact = json!({
        "type": "system",
        "subtype": "compact_boundary",
        "uuid": "cb-1",
        "parentUuid": "u-0",
        "timestamp": TS1,
    });
    let entry = written(run(&mut state, compact, "unused"));
    // 无论调用方带了什么 parentUuid，边界都切断旧链。
    assert_eq!(entry["parentUuid"], Value::Null);
    assert_eq!(entry["logicalParentUuid"], "u-0");
    // cursor 推进到 boundary。
    assert_eq!(state.cursor.as_deref(), Some("cb-1"));

    // 无历史：logicalParentUuid 也是 null。
    let mut fresh = ChainState::default();
    let compact = json!({
        "type": "system",
        "subtype": "compact_boundary",
        "uuid": "cb-0",
        "timestamp": TS0,
    });
    let entry = written(run(&mut fresh, compact, "unused"));
    assert_eq!(entry["parentUuid"], Value::Null);
    assert_eq!(entry["logicalParentUuid"], Value::Null);
    assert_eq!(fresh.cursor.as_deref(), Some("cb-0"));
}

#[test]
fn assign_chain_revert_boundary_resolves_message_id_anchor() {
    let mut state = state_with(Some("u-9"));
    state.message_ids.insert("m-1".to_owned(), "u-1".to_owned());

    let revert = |anchor: Value| {
        json!({
            "type": "system",
            "subtype": "revert_boundary",
            "uuid": "rv-1",
            "timestamp": TS1,
            "anchor": anchor,
        })
    };

    // MessageId 命中 → 该消息的 uuid。
    let entry = written(run(
        &mut state,
        revert(json!({"MessageId": "m-1"})),
        "unused",
    ));
    assert_eq!(entry["parentUuid"], "u-1");
    assert!(entry.get("anchor").is_none(), "anchor 键不落盘");
    assert_eq!(state.cursor.as_deref(), Some("rv-1"));

    // MessageId 未命中 → null。
    let entry = written(run(
        &mut state,
        revert(json!({"MessageId": "m-404"})),
        "unused",
    ));
    assert_eq!(entry["parentUuid"], Value::Null);
    assert!(entry.get("anchor").is_none());

    // Uuid 直接采用（优先于 MessageId）。
    let entry = written(run(
        &mut state,
        revert(json!({"Uuid": "u-7", "MessageId": "m-1"})),
        "unused",
    ));
    assert_eq!(entry["parentUuid"], "u-7");
    assert!(entry.get("anchor").is_none());
    assert_eq!(state.cursor.as_deref(), Some("rv-1"));

    // anchor 缺失 / null / 非对象 / 对象但无可用键 → null，开新链。
    for compact in [
        json!({
            "type": "system",
            "subtype": "revert_boundary",
            "uuid": "rv-2",
            "timestamp": TS1,
        }),
        json!({
            "type": "system",
            "subtype": "revert_boundary",
            "uuid": "rv-2",
            "timestamp": TS1,
            "anchor": null,
        }),
        json!({
            "type": "system",
            "subtype": "revert_boundary",
            "uuid": "rv-2",
            "timestamp": TS1,
            "anchor": "u-1",
        }),
        json!({
            "type": "system",
            "subtype": "revert_boundary",
            "uuid": "rv-2",
            "timestamp": TS1,
            "anchor": {"Uuid": 7, "MessageId": []},
        }),
    ] {
        let entry = written(run(&mut state, compact, "unused"));
        assert_eq!(entry["parentUuid"], Value::Null, "{entry}");
        assert!(entry.get("anchor").is_none(), "{entry}");
    }
    assert_eq!(state.cursor.as_deref(), Some("rv-2"));
}

#[test]
fn assign_chain_tool_result_points_to_source_assistant() {
    let mut state = state_with(Some("u-9"));
    let tool_result = json!({
        "type": "user",
        "uuid": "t-1",
        "timestamp": TS1,
        "sourceToolAssistantUuid": "a-1",
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "x"}]},
    });
    let entry = written(run(&mut state, tool_result, "unused"));
    assert_eq!(entry["parentUuid"], "a-1");
    assert!(entry.get("sourceToolAssistantUuid").is_none(), "键被移除");
    assert_eq!(state.cursor.as_deref(), Some("t-1"));

    // 空串 / null 不是有效来源：parentUuid 退回游标；键同样不落盘。
    for source in [json!(""), Value::Null] {
        let cursor = state.cursor.clone();
        let mut tool_result = json!({
            "type": "user",
            "uuid": "t-2",
            "timestamp": TS1,
            "message": {"role": "user", "content": "ok"},
        });
        tool_result["sourceToolAssistantUuid"] = source;
        let entry = written(run(&mut state, tool_result, "unused"));
        assert_eq!(entry["parentUuid"], cursor.as_deref().unwrap());
        assert!(entry.get("sourceToolAssistantUuid").is_none(), "{entry}");
    }

    // 非 user 型消息不受该规则影响。
    let assistant = json!({
        "type": "assistant",
        "uuid": "a-2",
        "timestamp": TS1,
        "sourceToolAssistantUuid": "a-1",
        "message": message_body("x"),
    });
    let entry = written(run(&mut state, assistant, "unused"));
    assert_eq!(entry["parentUuid"], "t-2");
    assert_eq!(entry["sourceToolAssistantUuid"], "a-1");
}

#[test]
fn assign_chain_duplicate_uuid_returns_original_revision() {
    let mut state = state_with(Some("u-0"));
    state.recorded.insert("u-1".to_owned(), 7);
    let duplicate = json!({
        "type": "assistant",
        "uuid": "u-1",
        "timestamp": TS1,
        "message": message_body("again"),
    });
    let before = state.clone();
    assert_eq!(
        run(&mut state, duplicate, "unused"),
        ChainOutcome::Duplicate(7)
    );
    // 游标与 message_ids 都不变。
    assert_eq!(state, before);

    // 调用方补号撞上已记录 uuid 同样判重。
    let no_uuid = json!({"type": "assistant", "timestamp": TS1});
    assert_eq!(run(&mut state, no_uuid, "u-1"), ChainOutcome::Duplicate(7));
    assert_eq!(state, before);
}

#[test]
fn assign_chain_fills_missing_uuid_and_timestamp() {
    let mut state = ChainState::default();
    let bare = json!({
        "type": "assistant",
        "message": {"id": "m-9", "role": "assistant", "content": "x"},
    });
    let entry = written(run(&mut state, bare, "new-1"));
    assert_eq!(entry["uuid"], "new-1");
    assert_eq!(entry["timestamp"], FALLBACK);
    assert_eq!(state.cursor.as_deref(), Some("new-1"));
    assert_eq!(
        state.message_ids.get("m-9").map(String::as_str),
        Some("new-1")
    );

    // null / 空串 / 非字符串同样视为缺失。
    for (uuid, timestamp) in [
        (Value::Null, json!("")),
        (json!(7), Value::Null),
        (json!(""), json!(1_700_000_000_000_u64)),
    ] {
        let mut entry = json!({"type": "assistant"});
        entry["uuid"] = uuid;
        entry["timestamp"] = timestamp;
        let entry = written(run(&mut state, entry, "new-2"));
        assert_eq!(entry["uuid"], "new-2");
        assert_eq!(entry["timestamp"], FALLBACK, "{entry}");
    }

    // message.id 首个胜出：后来的同 id 消息不覆盖。
    let again = json!({
        "type": "assistant",
        "uuid": "new-3",
        "timestamp": TS1,
        "message": {"id": "m-9", "role": "assistant", "content": "y"},
    });
    written(run(&mut state, again, "unused"));
    assert_eq!(
        state.message_ids.get("m-9").map(String::as_str),
        Some("new-1")
    );
    assert_eq!(state.cursor.as_deref(), Some("new-3"));

    // 空串 / 非字符串 message.id 不登记。
    let blank = json!({
        "type": "assistant",
        "uuid": "new-4",
        "timestamp": TS1,
        "message": {"id": "", "role": "assistant", "content": "z"},
    });
    written(run(&mut state, blank, "unused"));
    assert!(!state.message_ids.contains_key(""));
    assert_eq!(state.message_ids.len(), 1);
}

#[test]
fn assign_chain_passes_non_chain_entries_through_unchanged() {
    let mut state = state_with(Some("u-0"));
    state.message_ids.insert("m-1".to_owned(), "u-1".to_owned());
    let before = state.clone();
    // 非链条目（含类别未知的条目）不改任何字段，也不动 state。
    for entry in [
        json!({"type": "summary", "leafUuid": "u-1", "summary": "s"}),
        json!({"type": "file-history-snapshot", "messageId": "u-1", "snapshot": {}}),
        json!({"type": "nope", "uuid": null, "timestamp": ""}),
    ] {
        assert_eq!(
            run(&mut state, entry.clone(), "unused"),
            ChainOutcome::Write(entry)
        );
    }
    assert_eq!(state, before);
}

#[test]
fn assign_chain_rejects_non_object_entries() {
    let mut state = state_with(Some("u-0"));
    let before = state.clone();
    for entry in [
        json!(null),
        json!(1),
        json!("user"),
        json!([{"type": "user"}]),
    ] {
        let error = assign_chain(&mut state, entry, "unused".to_owned(), FALLBACK)
            .expect_err("non-object entries are rejected");
        assert!(
            matches!(
                error,
                TranscriptError::BackendError { ref session_id, ref reason }
                    if session_id.is_empty() && reason == "entry is not a JSON object"
            ),
            "{error:?}"
        );
    }
    assert_eq!(state, before);
}

#[test]
fn assign_chain_legacy_progress_does_not_advance_cursor() {
    let mut state = state_with(Some("u-0"));
    let entry = written(run(
        &mut state,
        json!({"type": "progress", "progress": {"type": "spinner"}}),
        "p-1",
    ));
    assert_eq!(entry["parentUuid"], "u-0");
    assert_eq!(entry["uuid"], "p-1");
    assert_eq!(state.cursor.as_deref(), Some("u-0"));
    // 不推进 → 不登记 message.id。
    let mut with_id = json!({"type": "progress", "uuid": "p-2", "message": {"id": "mp"}});
    with_id["timestamp"] = json!(TS1);
    written(run(&mut state, with_id, "unused"));
    assert!(state.message_ids.is_empty());
}

// ---------- 写侧：chain_state_from_records ----------

#[test]
fn chain_state_from_records_derives_cursor_from_active_leaf() {
    let mut records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "1"),
        msg("d", Some("m0"), TS0, "dead"),
        user_msg("t", Some("m1"), TS3, "tool"),
    ]);
    // 给 m0 与 d 同一个 message.id：文件序首个胜出。
    records[0].entry["message"]["id"] = json!("M0");
    records[2].entry["message"]["id"] = json!("M0");
    records[1].entry["message"]["id"] = json!("M1");

    let state = chain_state_from_records(&records);
    // 终端 {d, t}；t 时间戳最大 → 活动叶子。
    assert_eq!(state.cursor.as_deref(), Some("t"));
    let mut expected_recorded = HashMap::new();
    expected_recorded.insert("m0".to_owned(), 0);
    expected_recorded.insert("m1".to_owned(), 1);
    expected_recorded.insert("d".to_owned(), 2);
    expected_recorded.insert("t".to_owned(), 3);
    assert_eq!(state.recorded, expected_recorded);
    let mut expected_ids = HashMap::new();
    expected_ids.insert("M0".to_owned(), "m0".to_owned());
    expected_ids.insert("M1".to_owned(), "m1".to_owned());
    assert_eq!(state.message_ids, expected_ids);
}

#[test]
fn chain_state_from_records_handles_progress_tail_and_empty_input() {
    // 终端 progress 不是叶子：游标取其最近非 progress 祖先。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "1"),
        progress("p", Some("m1"), TS9),
    ]);
    assert_eq!(
        chain_state_from_records(&records).cursor.as_deref(),
        Some("m1")
    );
    assert_eq!(chain_state_from_records(&records).recorded.len(), 3);

    // 只有 progress：活动叶子回退为文件末条链条目，仍为 progress，且无可达祖先 → None。
    let records = numbered(vec![progress("p", None, TS1)]);
    let state = chain_state_from_records(&records);
    assert_eq!(state.cursor, None);
    assert_eq!(state.recorded.get("p"), Some(&0));

    assert_eq!(chain_state_from_records(&[]), ChainState::default());
    // 非链条目不进 recorded / message_ids。
    let records = numbered(vec![summary("m0"), file_history_snapshot("m0")]);
    assert_eq!(chain_state_from_records(&records), ChainState::default());
}

// ---------- 读侧：active_leaf ----------

#[test]
fn active_leaf_picks_max_timestamp_then_file_order() {
    let mut records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "1"),
        msg("d", Some("m0"), TS2, "same ts, later in file"),
    ]);
    assert_eq!(active_leaf(&records), Some(2));
    records[2].entry["timestamp"] = json!(TS0);
    assert_eq!(active_leaf(&records), Some(1));

    // 部分 leaf 时间戳不可解析：只在可解析的 leaf 中比较。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("d", Some("m0"), TS2, "1"),
        msg("m1", Some("m0"), "yesterday", "2"),
    ]);
    assert_eq!(active_leaf(&records), Some(1));
}

#[test]
fn active_leaf_falls_back_to_last_chain_entry_without_parseable_timestamps() {
    let records = numbered(vec![
        msg("m0", None, "yesterday", "0"),
        user_msg("m1", Some("m0"), "nope", "1"),
        summary("m0"),
    ]);
    assert_eq!(active_leaf(&records), Some(1));
}

#[test]
fn active_leaf_bridges_terminal_progress_to_its_ancestor() {
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "1"),
        progress("p", Some("m1"), TS9),
        summary("m0"),
    ]);
    assert_eq!(active_leaf(&records), Some(1));

    // progress 无可达祖先 → 不是叶子；无叶子 → 文件末条链条目。
    let records = numbered(vec![progress("p", None, TS9), summary("x")]);
    assert_eq!(active_leaf(&records), Some(0));
}

#[test]
fn active_leaf_ignores_compact_pre_tail_and_takes_a_terminal_boundary() {
    // m0 被 CompactBoundary 的 logicalParentUuid 引用：压缩前尾条目不算叶子（已沉没，设计如此）；
    // 终端 CompactBoundary 自己就是叶子（R31）→ 唯一的叶子是 cb。
    let records = numbered(vec![
        msg("m0", None, TS9, "0"),
        compact_boundary("cb", Some("m0"), TS1),
    ]);
    assert_eq!(active_leaf(&records), Some(1));
    assert_eq!(view_of(&records), ["cb"], "自 cb 回溯在边界处停");

    // 压缩后有消息：叶子是 cb 与 m1，m1 时间戳更晚 → 活动叶子。
    let records = numbered(vec![
        msg("m0", None, TS9, "0"),
        compact_boundary("cb", Some("m0"), TS1),
        msg("m1", Some("cb"), TS2, "1"),
    ]);
    assert_eq!(active_leaf(&records), Some(2));

    // 终端 RevertBoundary 是叶子。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        revert_boundary("rv", Some("m0"), TS2),
    ]);
    assert_eq!(active_leaf(&records), Some(1));
}

/// 评审复现（R31）：`u0 > a1 > rv(parent=u0) > u2(parent=rv) > a2(parent=u2) > cb(logical=a2)`。
///
/// 终端 CompactBoundary 是"压缩之后还没有新消息"时的链尾，必须是叶子。修复前 cb 不贡献叶子，唯一的
/// 叶子是死分支终端 a1：默认视图退化成 `[u0, a1]`，写侧游标也落到 a1——下一条消息会挂到已被回退的
/// 回答上。
#[test]
fn terminal_compact_boundary_is_the_active_leaf_even_with_a_dead_branch_terminal() {
    let records = numbered(vec![
        user_msg("u0", None, TS0, "q1"),
        msg("a1", Some("u0"), TS1, "reverted answer"),
        revert_boundary("rv", Some("u0"), TS2),
        user_msg("u2", Some("rv"), TS3, "q2"),
        msg("a2", Some("u2"), TS4, "answer 2"),
        compact_boundary("cb", Some("a2"), TS5),
    ]);
    // 叶子 = {a1, cb}；cb 时间戳最大 → 活动叶子。
    assert_eq!(active_leaf(&records), Some(5));
    // 写侧游标：cb 不是 progress，不做桥接，直接取其 uuid。
    assert_eq!(
        chain_state_from_records(&records).cursor.as_deref(),
        Some("cb")
    );

    // 默认视图（keep_pre_compact = false）：自 cb 回溯，在 CompactBoundary 处停 → 只有 cb。
    // 闭包也不会并入别的条目：孤儿恢复只认物理位置在最后一个 CompactBoundary **之后**的条目，
    // 压缩前的五条全部在它之前。所以按回溯规则得到的是 `[cb]`，不是全部六条。
    assert_eq!(view_of(&records), ["cb"]);
    // keep_pre_compact：沿 logicalParentUuid 回到压缩前的活动链；a1 是被 rv 回退掉的死分支，
    // 不在回溯路径上，仍在视图外。
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["u0", "rv", "u2", "a2", "cb"]
    );
    // 只有调用方显式保留死分支时才是全部六条。
    assert_eq!(
        view_with(&records, opts(|o| o.keep_dead_branches = true)),
        ["u0", "a1", "rv", "u2", "a2", "cb"]
    );
    assert_eq!(
        view_with(&records, opts(|o| o.keep_all_leaves = true)),
        ["u0", "a1", "rv", "u2", "a2", "cb"]
    );
}

/// 评审记录里的另一种写法 `rv(parent = a1)`（回退边界挂在被回退的回答上）：压缩前是一条直线，
/// keep_pre_compact 回溯 `cb → a2 → u2 → rv → a1 → u0`，六条全部回到视图；默认视图仍只有 cb。
/// 这个形态在修复前后结果相同，钉住的是回溯规则本身。
#[test]
fn keep_pre_compact_walks_the_whole_pre_compact_chain_up_to_a_terminal_compact_boundary() {
    let records = numbered(vec![
        user_msg("u0", None, TS0, "q1"),
        msg("a1", Some("u0"), TS1, "answer"),
        revert_boundary("rv", Some("a1"), TS2),
        user_msg("u2", Some("rv"), TS3, "q2"),
        msg("a2", Some("u2"), TS4, "answer 2"),
        compact_boundary("cb", Some("a2"), TS5),
    ]);
    // 没有任何 TranscriptMessage / RevertBoundary 终端：唯一的叶子是 cb。
    assert_eq!(active_leaf(&records), Some(5));
    assert_eq!(
        chain_state_from_records(&records).cursor.as_deref(),
        Some("cb")
    );
    assert_eq!(view_of(&records), ["cb"]);
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["u0", "a1", "rv", "u2", "a2", "cb"]
    );
}

#[test]
fn active_leaf_returns_none_without_chain_entries() {
    assert_eq!(active_leaf(&[]), None);
    let records = numbered(vec![summary("x"), file_history_snapshot("x")]);
    assert_eq!(active_leaf(&records), None);
}

// ---------- 读侧：reachable_view ----------

#[test]
fn reachable_view_returns_linear_chain_in_order() {
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "1"),
        msg("m2", Some("m1"), TS3, "2"),
    ]);
    assert_eq!(reachable_view(&records, &ReadOptions::default()), [0, 1, 2]);
    assert_eq!(view_of(&records), ["m0", "m1", "m2"]);
    assert_eq!(
        reachable_view(&[], &ReadOptions::default()),
        Vec::<usize>::new()
    );
}

#[test]
fn reachable_view_skips_messages_before_revert_boundary() {
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "reverted"),
        revert_boundary("rv", Some("m0"), TS3),
        msg("m2", Some("rv"), TS4, "2"),
    ]);
    assert_eq!(view_of(&records), ["m0", "rv", "m2"]);
    assert_eq!(
        reachable_view(&records, &ReadOptions::default()),
        [0, 2, 3],
        "m1 为死分支"
    );
}

#[test]
fn reachable_view_keep_dead_branches_returns_everything() {
    let records = numbered(vec![
        summary("m0"),
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "reverted"),
        revert_boundary("rv", Some("m0"), TS3),
        msg("m2", Some("rv"), TS4, "2"),
    ]);
    for keep in [
        opts(|o| o.keep_dead_branches = true),
        opts(|o| o.keep_all_leaves = true),
    ] {
        assert_eq!(reachable_view(&records, &keep), [0, 1, 2, 3, 4]);
    }
    // 默认：summary 恒在视图，死分支 m1 不在。
    assert_eq!(view_of(&records), ["<summary>", "m0", "rv", "m2"]);
}

#[test]
fn reachable_view_dangling_parent_falls_back_to_physical_predecessor() {
    // b 的 parentUuid 悬空 → 取文件序上一条**链条目** a（跳过非链条目 summary）→ 继续到 m0。
    // 若回退成"上一条记录"（summary），回溯会在 summary 处停止，视图就只有 [2, 3]。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("a", Some("m0"), TS2, "1"),
        summary("m0"),
        msg("b", Some("ghost"), TS4, "2"),
    ]);
    assert_eq!(view_of(&records), ["m0", "a", "<summary>", "b"]);

    // 前面没有任何链条目 → 终止；非链条目照常。
    let records = numbered(vec![summary("x"), msg("b", Some("ghost"), TS1, "0")]);
    assert_eq!(reachable_view(&records, &ReadOptions::default()), [0, 1]);

    // CompactBoundary 的 logicalParentUuid 悬空同样回退（keep_pre_compact）。时间戳全部不可解析 →
    // 活动叶子回退为文件末条链条目 cb，回溯从 cb 开始。
    let records = numbered(vec![
        msg("m0", None, "nope", "0"),
        compact_boundary("cb", Some("ghost"), "nope"),
    ]);
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["m0", "cb"]
    );
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = false)),
        ["cb"]
    );

    // logical 悬空：cb 的 logicalParentUuid 不在索引里 → m0 没有被引用，它自己是终端消息叶子；
    // cb 是终端 CompactBoundary，同样是叶子（R31）。cb 时间戳更晚 → 活动叶子，默认视图自 cb
    // 回溯在边界处停，只剩 cb；m0 是边界之前的死分支。
    // 这里原先断言 `["m0"]`（"cb 是死分支"）：当时 CompactBoundary 不贡献叶子，m0 是唯一的叶子。
    // R31 把终端 CompactBoundary 改为叶子之后，这个结论随之翻转，断言刻意改成 `["cb"]`。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("ghost"), TS2),
    ]);
    assert_eq!(active_leaf(&records), Some(1));
    assert_eq!(view_of(&records), ["cb"]);
    // keep_pre_compact：悬空的 logical 回退到文件序上一条链条目 m0 → m0 回到视图。
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["m0", "cb"]
    );
    // 显式保留死分支时 m0 同样回到视图。
    assert_eq!(
        view_with(&records, opts(|o| o.keep_dead_branches = true)),
        ["m0", "cb"]
    );
}

#[test]
fn reachable_view_detects_cycle_and_returns_partial_chain() {
    let records = numbered(vec![
        msg("n0", None, TS1, "0"),
        msg("n1", Some("x"), TS2, "1"),
        msg("x", Some("y"), TS3, "2"),
        msg("y", Some("x"), TS4, "3"),
    ]);
    let view = reachable_view(&records, &ReadOptions::default());
    assert_eq!(view, [1, 2, 3], "含 n1,x,y 各一次，不含 n0");

    // 自环同样不 panic。
    let records = numbered(vec![msg("a", Some("a"), TS1, "self")]);
    assert_eq!(reachable_view(&records, &ReadOptions::default()), [0]);
}

#[test]
fn reachable_view_includes_parallel_block_siblings_and_tool_results() {
    let mut a1 = msg("a1", None, TS1, "chunk 1");
    a1.entry["message"]["id"] = json!("A");
    let mut a2 = msg("a2", Some("a1"), TS2, "chunk 2");
    a2.entry["message"]["id"] = json!("A");
    let records = numbered(vec![
        a1,
        a2,
        tool_result("t1", Some("a1"), TS3, "result of a1"),
        tool_result("t2", Some("a2"), TS4, "result of a2"),
        user_msg("u1", Some("a2"), TS5, "next prompt"),
    ]);
    assert_eq!(view_of(&records), ["a1", "a2", "t1", "t2", "u1"]);

    // 活动叶子只挂在 a1 下：a2 先按 message.id 并入，t2 / u1 再随 a2 并入（迭代至收敛）。
    let mut a1 = msg("a1", None, TS1, "chunk 1");
    a1.entry["message"]["id"] = json!("A");
    let mut a2 = msg("a2", Some("a1"), TS2, "chunk 2");
    a2.entry["message"]["id"] = json!("A");
    let records = numbered(vec![
        a1,
        a2,
        tool_result("t1", Some("a1"), TS5, "result of a1"),
        tool_result("t2", Some("a2"), TS3, "result of a2"),
        user_msg("u1", Some("a2"), TS4, "next prompt"),
    ]);
    assert_eq!(view_of(&records), ["a1", "a2", "t1", "t2", "u1"]);

    // 组内没有链上成员时不并入。
    let mut a3 = msg("a3", None, TS1, "orphan block");
    a3.entry["message"]["id"] = json!("B");
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS9, "1"),
        a3,
        tool_result("t3", Some("a3"), TS2, "result of a3"),
    ]);
    assert_eq!(view_of(&records), ["m0", "m1"]);
}

#[test]
fn reverted_plain_prompt_is_not_revived_by_the_parallel_rule() {
    // 每条 assistant 都带 message.id，单成员组是常态：普通 user 提示（无 toolUseResult）
    // 不是工具结果，不得被并行块规则并回。
    let mut a1 = msg("a1", Some("u0"), TS1, "1");
    a1.entry["message"]["id"] = json!("M1");
    let records = numbered(vec![
        user_msg("u0", None, TS0, "0"),
        a1,
        user_msg("u1", Some("a1"), TS2, "reverted prompt"),
        revert_boundary("rv", Some("a1"), TS3),
        msg("m3", Some("rv"), TS4, "after revert"),
    ]);
    assert_eq!(view_of(&records), ["u0", "a1", "rv", "m3"]);
}

#[test]
fn rewritten_message_versions_before_the_revert_boundary_are_not_merged() {
    // 跨分支重写：旧版本 a_old 与重写后的 a_new 共享 message.id，但旧版本在回退边界之前。
    // 边界之前的同 ID 记录属于被替换的旧分支，不能按并行块规则并回。
    let mut old = msg("a-old", Some("u0"), TS1, "old");
    old.entry["message"]["id"] = json!("M");
    let mut new = msg("a-new", Some("rv"), TS3, "new");
    new.entry["message"]["id"] = json!("M");
    let records = numbered(vec![
        user_msg("u0", None, TS0, "0"),
        old,
        revert_boundary("rv", Some("u0"), TS2),
        new,
    ]);
    assert_eq!(view_of(&records), ["u0", "rv", "a-new"]);
}

#[test]
fn tool_results_of_a_single_member_group_are_merged() {
    let mut a1 = msg("a1", Some("u0"), TS1, "1");
    a1.entry["message"]["id"] = json!("M1");
    let records = numbered(vec![
        user_msg("u0", None, TS0, "0"),
        a1,
        tool_result("t1", Some("a1"), TS2, "result 1"),
        tool_result("t2", Some("a1"), TS3, "result 2"),
        msg("a2", Some("t2"), TS4, "2"),
    ]);
    assert_eq!(view_of(&records), ["u0", "a1", "t1", "t2", "a2"]);

    // 没有 toolUseResult 但 message.content 含 tool_result 块，同样是工具结果。
    let mut a1 = msg("a1", Some("u0"), TS1, "1");
    a1.entry["message"]["id"] = json!("M1");
    let mut t1 = user_msg("t1", Some("a1"), TS2, "");
    t1.entry["message"]["content"] = json!([{"type": "tool_result", "tool_use_id": "x"}]);
    let records = numbered(vec![
        user_msg("u0", None, TS0, "0"),
        a1,
        t1,
        msg("a2", Some("t1"), TS3, "2"),
    ]);
    assert_eq!(view_of(&records), ["u0", "a1", "t1", "a2"]);
}

#[test]
fn tool_result_shape_comes_from_tool_use_result_or_content_blocks() {
    let mut entry = json!({"type": "user"});
    assert!(!is_tool_result(&entry), "普通 user 提示不是工具结果");
    entry["toolUseResult"] = json!({"stdout": "x"});
    assert!(is_tool_result(&entry));
    entry["toolUseResult"] = Value::Null;
    assert!(!is_tool_result(&entry), "null 不算");
    entry["message"] = json!({"role": "user", "content": [
        {"type": "text", "text": "hi"},
        {"type": "tool_result", "tool_use_id": "x"},
    ]});
    assert!(is_tool_result(&entry), "content 含 tool_result 块");
    entry["message"]["content"] = json!([{"type": "text"}, "tool_result", 7]);
    assert!(!is_tool_result(&entry), "只有块对象的 type 字段算数");
    entry["message"]["content"] = json!("tool_result");
    assert!(!is_tool_result(&entry), "content 不是数组");
    entry["type"] = json!("assistant");
    entry["toolUseResult"] = json!({});
    assert!(!is_tool_result(&entry), "非 user 型不是工具结果");
}

#[test]
fn parallel_rule_user_children_respect_the_boundary_position() {
    // 工具结果物理上在最后一个 RevertBoundary 之前：即使形态合法也不并回。
    let mut a1 = msg("a1", Some("u0"), TS1, "1");
    a1.entry["message"]["id"] = json!("M1");
    let records = numbered(vec![
        user_msg("u0", None, TS0, "0"),
        a1,
        tool_result("t1", Some("a1"), TS2, "reverted result"),
        revert_boundary("rv", Some("a1"), TS3),
        msg("m3", Some("rv"), TS4, "after revert"),
    ]);
    assert_eq!(view_of(&records), ["u0", "a1", "rv", "m3"]);

    // 边界之后的工具结果照常并入；非工具结果的 user 子条目只经孤儿恢复（挂接点在视图内）。
    let mut a1 = msg("a1", Some("u0"), TS1, "1");
    a1.entry["message"]["id"] = json!("M1");
    let records = numbered(vec![
        user_msg("u0", None, TS0, "0"),
        a1,
        revert_boundary("rv", Some("a1"), TS2),
        tool_result("t1", Some("a1"), TS3, "result after revert"),
        msg("m3", Some("rv"), TS5, "after revert"),
    ]);
    assert_eq!(view_of(&records), ["u0", "a1", "rv", "t1", "m3"]);
}

#[test]
fn orphan_recovery_does_not_revive_reverted_messages() {
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "reverted"),
        user_msg("o", Some("m0"), TS3, "reverted prompt"),
        revert_boundary("rv", Some("m0"), TS4),
        msg("m3", Some("rv"), TS5, "2"),
    ]);
    assert_eq!(view_of(&records), ["m0", "rv", "m3"]);
    // m1、o 物理在 revert 之前不恢复。
    assert_eq!(reachable_view(&records, &ReadOptions::default()), [0, 3, 4]);
}

#[test]
fn orphan_after_compact_boundary_is_reattached() {
    // brief 场景。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("m0"), TS2),
        msg("m1", None, TS3, "1"),
        msg("o", Some("m1"), TS4, "orphan"),
    ]);
    assert_eq!(view_of(&records), ["m1", "o"], "视图含 o");

    // 真正的孤儿：m2 是活动叶子，o 不在回溯路径上但在最后一个 CompactBoundary 之后、
    // parentUuid 指向视图内的 m1 → BFS 挂回。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("m0"), TS2),
        msg("m1", Some("cb"), TS3, "1"),
        msg("o", Some("m1"), TS4, "orphan"),
        msg("m2", Some("m1"), TS5, "2"),
    ]);
    assert_eq!(view_of(&records), ["cb", "m1", "o", "m2"]);
    // keep_pre_compact 只影响回溯，边界前的 m0 不经孤儿恢复复活。
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["m0", "cb", "m1", "o", "m2"]
    );

    // 边界之前的孤儿属"设计上已沉没"，不恢复。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("o0", Some("m0"), TS2, "sunken orphan"),
        compact_boundary("cb", Some("m0"), TS3),
        msg("m1", Some("cb"), TS4, "1"),
    ]);
    assert_eq!(view_of(&records), ["cb", "m1"]);
    // 即使 keep_pre_compact 把 m0 带回视图，边界前的 o0 也不恢复（挂接点在视图内也不行）。
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["m0", "cb", "m1"]
    );

    // 恢复是 BFS 收敛的：孤儿的后代（parent 指向已恢复的孤儿）一并挂回。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("m0"), TS2),
        msg("m1", Some("cb"), TS3, "1"),
        msg("o", Some("m1"), TS4, "orphan"),
        msg("oc", Some("o"), TS4, "orphan child"),
        msg("m2", Some("m1"), TS5, "2"),
    ]);
    assert_eq!(view_of(&records), ["cb", "m1", "o", "oc", "m2"]);
}

#[test]
fn orphan_recovery_without_any_boundary_reattaches_streaming_orphans() {
    // 没有 boundary 时下界为 -1：挂在链上的孤儿全部允许恢复（升序返回，故 o 在 m1 之后）。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS3, "1"),
        msg("o", Some("m0"), TS2, "streaming orphan"),
    ]);
    assert_eq!(view_of(&records), ["m0", "m1", "o"]);
    // 悬空 parent（不在 uuid 索引中）的条目不是孤儿候选。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS2, "1"),
        msg("g", Some("ghost"), TS0, "dangling"),
    ]);
    assert_eq!(view_of(&records), ["m0", "m1"]);
}

#[test]
fn orphan_recovery_never_revives_legacy_progress() {
    // 终端 progress 挂在链上消息 m1、位于最后一个 boundary 之后：不是孤儿候选，不复活。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("m0"), TS2),
        msg("m1", Some("cb"), TS3, "1"),
        progress("p", Some("m1"), TS4),
        msg("m2", Some("m1"), TS5, "2"),
    ]);
    assert_eq!(view_of(&records), ["cb", "m1", "m2"]);

    // 同一条 progress 落在回溯路径上（是活动叶子 m2 的祖先）：照常入视图。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("m0"), TS2),
        msg("m1", Some("cb"), TS3, "1"),
        progress("p", Some("m1"), TS4),
        msg("m2", Some("p"), TS5, "2"),
    ]);
    assert_eq!(view_of(&records), ["cb", "m1", "p", "m2"]);
}

#[test]
fn compact_boundary_cuts_chain_unless_keep_pre_compact() {
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("m0"), TS2),
        msg("m1", Some("cb"), TS3, "1"),
    ]);
    assert_eq!(view_of(&records), ["cb", "m1"]);
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["m0", "cb", "m1"]
    );
    // logicalParentUuid 为 null 时即使 keep_pre_compact 也停。
    let records = numbered(vec![
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", None, TS2),
        msg("m1", Some("cb"), TS3, "1"),
    ]);
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["cb", "m1"]
    );
}

#[test]
fn post_compact_only_drops_entries_before_last_boundary() {
    let records = numbered(vec![
        summary("m0"),
        msg("m0", None, TS1, "0"),
        compact_boundary("cb1", Some("m0"), TS2),
        msg("m1", Some("cb1"), TS3, "1"),
        compact_boundary("cb2", Some("m1"), TS4),
        msg("m2", Some("cb2"), TS5, "2"),
    ]);
    // 最后一个 CompactBoundary 之前的全部记录（含非链条目）丢弃，boundary 本身保留。
    assert_eq!(
        view_with(&records, opts(|o| o.post_compact_only = true)),
        ["cb2", "m2"]
    );
    // 下标仍是原 records 的下标。
    assert_eq!(
        reachable_view(&records, &opts(|o| o.post_compact_only = true)),
        [4, 5]
    );
    // 默认：非链条目恒在视图；回溯在 cb2 停。
    assert_eq!(view_of(&records), ["<summary>", "cb2", "m2"]);
    assert_eq!(
        view_with(&records, opts(|o| o.keep_pre_compact = true)),
        ["<summary>", "m0", "cb1", "m1", "cb2", "m2"]
    );
    // 截断先于回溯：cb2 的 logical 指向已丢弃的 m1 → 悬空且无前驱 → 停。
    assert_eq!(
        view_with(
            &records,
            opts(|o| {
                o.post_compact_only = true;
                o.keep_pre_compact = true;
            })
        ),
        ["cb2", "m2"]
    );
    // 没有 CompactBoundary：不丢弃任何记录。
    let records = numbered(vec![summary("x"), msg("m0", None, TS1, "0")]);
    assert_eq!(
        view_with(&records, opts(|o| o.post_compact_only = true)),
        ["<summary>", "m0"]
    );
    // keep_dead_branches 在截断后的范围内生效。
    let records = numbered(vec![
        summary("x"),
        msg("m0", None, TS1, "0"),
        compact_boundary("cb", Some("m0"), TS2),
        msg("m1", Some("cb"), TS3, "1"),
        msg("d", Some("cb"), TS4, "dead"),
    ]);
    assert_eq!(
        view_with(
            &records,
            opts(|o| {
                o.post_compact_only = true;
                o.keep_dead_branches = true;
            })
        ),
        ["cb", "m1", "d"]
    );
}

#[test]
fn non_chain_entries_are_always_in_view() {
    let records = numbered(vec![
        summary("m0"),
        file_history_snapshot("m0"),
        msg("m0", None, TS1, "0"),
        msg("m1", Some("m0"), TS3, "1"),
        msg("d", Some("m0"), TS2, "dead"),
        summary("m1"),
    ]);
    // d 没有 boundary 约束、挂在视图内的 m0 上 → 作为流式孤儿恢复；非链条目无论如何恒在。
    // 视图按文件下标升序返回。
    assert_eq!(
        view_of(&records),
        [
            "<summary>",
            "<file-history-snapshot>",
            "m0",
            "m1",
            "d",
            "<summary>"
        ]
    );
    assert_eq!(
        reachable_view(&records, &ReadOptions::default()),
        [0, 1, 2, 3, 4, 5]
    );
    // 加一道 RevertBoundary 后 d 不再恢复，但非链条目仍在。
    let records = numbered(vec![
        summary("m0"),
        file_history_snapshot("m0"),
        msg("m0", None, TS1, "0"),
        msg("d", Some("m0"), TS2, "dead"),
        revert_boundary("rv", Some("m0"), TS3),
        msg("m1", Some("rv"), TS4, "1"),
    ]);
    assert_eq!(
        view_of(&records),
        ["<summary>", "<file-history-snapshot>", "m0", "rv", "m1"]
    );
}
