use super::*;
use serde_json::json;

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

fn header() -> EntryRecord {
    record(
        0,
        json!({"type": "format", "version": 2, "timestamp": "2026-01-01T00:00:00Z"}),
    )
}

/// 一条会话消息的读取形态：`type` 就是消息类型，内容块以 `part_type` 判别。
fn message(uuid: &str, id: &str, role: &str) -> EntryValue {
    json!({
        "type": role,
        "uuid": uuid,
        "timestamp": "2026-01-01T00:00:01Z",
        "message": {"id": id, "content": [{"part_type": "text", "text": id}]},
    })
}

/// 一条压缩边界的写入形态：`type=system` 加 `subtype=compact_boundary`，`message` 是空信封。
fn boundary(uuid: &str) -> EntryValue {
    json!({
        "type": "system",
        "subtype": "compact_boundary",
        "uuid": uuid,
        "timestamp": "2026-01-01T00:00:03Z",
        "message": {"id": "", "content": []},
    })
}

fn content(revision: Revision, uuid: &str, id: &str, role: &str) -> EntryRecord {
    record(revision, message(uuid, id, role))
}

fn op(revision: Revision, kind: &str, extra: serde_json::Value) -> EntryRecord {
    let mut payload = json!({"kind": kind});
    if let (Some(map), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
    record(
        revision,
        json!({
            "type": "op",
            "uuid": format!("op-{revision}"),
            "timestamp": "2026-01-01T00:00:02Z",
            "op": payload,
        }),
    )
}

/// 一条操作条目的落盘形态：`type=operation`，操作种类写在顶层 `subtype`，载荷平铺在条目顶层。
fn operation(revision: Revision, kind: &str, extra: serde_json::Value) -> EntryRecord {
    let mut entry = json!({
        "type": "operation",
        "subtype": kind,
        "uuid": format!("op-{revision}"),
        "timestamp": "2026-01-01T00:00:02Z",
    });
    if let (Some(map), Some(extra)) = (entry.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
    record(revision, entry)
}

fn ids(replayed: &Replayed) -> Vec<String> {
    replayed
        .records
        .iter()
        .map(|record| {
            record.entry["message"]["id"]
                .as_str()
                .unwrap_or("<none>")
                .to_owned()
        })
        .collect()
}

/// 重放结果里各记录的 `uuid`；压缩边界没有消息标识，按 uuid 辨认。
fn uuids(replayed: &Replayed) -> Vec<String> {
    replayed
        .records
        .iter()
        .map(|record| record.entry["uuid"].as_str().unwrap_or("<none>").to_owned())
        .collect()
}

fn plain() -> Vec<EntryRecord> {
    vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        content(3, "u2", "msg-3", "user"),
    ]
}

// ---------- 版本头 ----------

#[test]
fn empty_transcript_replays_to_nothing() {
    let replayed = replay(&[], &ReplayOptions::default()).expect("empty is valid");
    assert!(replayed.records.is_empty());
}

#[test]
fn missing_header_is_unsupported() {
    let records = vec![content(1, "u1", "msg-1", "user")];
    assert!(matches!(
        replay(&records, &ReplayOptions::default()),
        Err(ReplayError::UnsupportedFormat { found: None })
    ));
}

#[test]
fn wrong_version_is_unsupported() {
    let records = vec![record(0, json!({"type": "format", "version": 1}))];
    assert!(matches!(
        replay(&records, &ReplayOptions::default()),
        Err(ReplayError::UnsupportedFormat { found: Some(1) })
    ));
}

// ---------- 追加 ----------

#[test]
fn content_entries_append_in_file_order() {
    let replayed = replay(&plain(), &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-2", "msg-3"]);
}

#[test]
fn metadata_is_kept_out_of_the_view_but_returned_after_messages() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        record(2, json!({"type": "tag", "tag": "x"})),
        content(3, "a1", "msg-2", "assistant"),
        record(4, json!({"type": "mode", "mode": "normal"})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    let kinds: Vec<&str> = replayed
        .records
        .iter()
        .map(|record| record.entry["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["user", "assistant", "tag", "mode"]);
}

#[test]
fn duplicate_uuid_on_content_is_diagnosed_and_dropped() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "u1", "msg-2", "assistant"),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1"]);
    assert_eq!(replayed.diagnostics.len(), 1);
}

// ---------- insert ----------

#[test]
fn insert_before_anchor_places_message_at_that_position() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        op(
            3,
            "insert",
            json!({"anchor": "a1", "with": [message("x1", "msg-x", "user")]}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-x", "msg-2"]);
}

#[test]
fn insert_without_anchor_appends_at_the_end() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        op(
            2,
            "insert",
            json!({"with": [message("x1", "msg-x", "user")]}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-x"]);
}

#[test]
fn insert_with_missing_anchor_is_skipped() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        op(
            2,
            "insert",
            json!({"anchor": "nope", "with": [message("x1", "msg-x", "user")]}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1"]);
    assert_eq!(replayed.diagnostics.len(), 1);
}

// ---------- delete ----------

#[test]
fn delete_single_message() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        content(3, "u2", "msg-3", "user"),
        op(4, "delete", json!({"from": "a1", "to": "a1"})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-3"]);
}

#[test]
fn delete_range_removes_everything_between() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        content(3, "u2", "msg-3", "user"),
        content(4, "a2", "msg-4", "assistant"),
        op(5, "delete", json!({"from": "a1", "to": "u2"})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-4"]);
}

#[test]
fn operation_entries_apply_their_persisted_range() {
    // `type=operation` 与升级前的两种操作条目等价：删掉 a1 与 u2 之间的消息。
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        content(3, "u2", "msg-3", "user"),
        content(4, "a2", "msg-4", "assistant"),
        operation(5, "delete", json!({"from": "a1", "to": "u2"})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-4"]);
    assert!(replayed.diagnostics.is_empty());
}

#[test]
fn delete_first_of_many_keeps_the_rest_untouched() {
    let mut records = vec![header()];
    for index in 1..=10 {
        records.push(content(
            index as u64,
            &format!("m{index}"),
            &format!("msg-{index}"),
            "user",
        ));
    }
    records.push(op(11, "delete", json!({"from": "m1", "to": "m1"})));
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    let expected: Vec<String> = (2..=10).map(|index| format!("msg-{index}")).collect();
    assert_eq!(ids(&replayed), expected);
    // 被删除消息的 uuid 全部重新对齐：视图里不应出现 m1
    assert!(
        !replayed
            .records
            .iter()
            .any(|record| record.entry["uuid"] == "m1")
    );
}

#[test]
fn delete_with_unknown_endpoint_is_skipped() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        op(3, "delete", json!({"from": "u1", "to": "gone"})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-2"]);
    assert_eq!(replayed.diagnostics.len(), 1);
}

// ---------- replace ----------

#[test]
fn replace_swaps_the_range_for_inline_entries() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        content(3, "u2", "msg-3", "user"),
        op(
            4,
            "replace",
            json!({"from": "a1", "to": "a1", "with": [message("n1", "msg-new", "assistant")]}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-new", "msg-3"]);
}

#[test]
fn replace_with_empty_payload_deletes_the_range() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        op(3, "replace", json!({"from": "a1", "to": "a1", "with": []})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1"]);
}

// ---------- rewind ----------

#[test]
fn rewind_removes_anchor_and_everything_after() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        content(3, "u2", "msg-3", "user"),
        op(4, "rewind", json!({"anchor": "a1"})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1"]);
}

#[test]
fn rewind_without_anchor_clears_the_view() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        op(2, "rewind", json!({})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert!(ids(&replayed).is_empty());
}

/// init 条目固定排在输出最前，且不会被 rewind 清掉：`load_init` 依赖第一条就是它。
#[test]
fn init_entry_is_pinned_ahead_of_the_view_and_survives_rewind() {
    let init = record(
        1,
        json!({
            "type": "system",
            "subtype": "init",
            "uuid": "init",
            "timestamp": "2026-01-01T00:00:00Z",
            "cwd": "/tmp",
        }),
    );
    let records = vec![
        header(),
        init,
        content(2, "u1", "msg-1", "user"),
        op(3, "rewind", json!({})),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    let ids: Vec<Option<&str>> = replayed
        .records
        .iter()
        .map(|record| record.entry["message"]["id"].as_str())
        .collect();
    assert_eq!(replayed.records.len(), 1);
    assert_eq!(ids, [None]);
    assert_eq!(replayed.records[0].entry["uuid"], "init");
}

/// init 条目排在有消息的视图之前：`load_init` 只读第一条。
#[test]
fn init_entry_comes_first_even_when_the_view_has_messages() {
    let init = record(
        1,
        json!({"type": "system", "subtype": "init", "uuid": "init", "cwd": "/tmp"}),
    );
    let records = vec![header(), init, content(2, "u1", "msg-1", "user")];

    let replayed = replay(&records, &ReplayOptions::default()).unwrap();

    assert_eq!(uuids(&replayed), ["init", "u1"]);
}

// ---------- compact ----------

fn compact_fixture() -> Vec<EntryRecord> {
    let mut records = vec![header()];
    records.push(content(1, "u1", "msg-1", "user"));
    records.push(content(2, "a1", "msg-2", "assistant"));
    records.push(op(
        3,
        "compact",
        json!({
            "from": "u1",
            "to": "a1",
            "with": [
                boundary("b1"),
                {"type": "user", "uuid": "s1", "timestamp": "2026-01-01T00:00:03Z",
                 "isCompactSummary": true,
                 "message": {"id": "compact-summary-op-3",
                             "content": [{"part_type": "text", "text": "summary"}]}},
            ],
        }),
    ));
    records
}

#[test]
fn compact_replaces_the_whole_range_with_boundary_and_summary() {
    let replayed = replay(&compact_fixture(), &ReplayOptions::default()).unwrap();
    assert_eq!(uuids(&replayed), ["b1", "s1"]);
    assert_eq!(
        replayed.records[1].entry["message"]["id"],
        "compact-summary-op-3"
    );
    assert_eq!(
        replayed.records[1].entry["isCompactSummary"],
        serde_json::Value::Bool(true)
    );
}

#[test]
fn compact_keeps_the_tail_outside_the_range() {
    let mut records = compact_fixture();
    records.push(content(4, "u2", "msg-3", "user"));
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(uuids(&replayed), ["b1", "s1", "u2"]);
}

#[test]
fn post_compact_only_starts_at_the_last_compact_op() {
    let mut records = compact_fixture();
    records.push(content(4, "u2", "msg-3", "user"));
    let replayed = replay(
        &records,
        &ReplayOptions {
            post_compact_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(uuids(&replayed), ["b1", "s1", "u2"]);
}

#[test]
fn keep_pre_compact_keeps_old_messages_and_appends_the_summary() {
    let replayed = replay(
        &compact_fixture(),
        &ReplayOptions {
            keep_pre_compact: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(uuids(&replayed), ["u1", "a1", "b1", "s1"]);
}

/// 第二次压缩：`[b1 s1 u2]` 被换成 `[b2 s2]`，再追加一条消息。
fn twice_compacted_fixture() -> Vec<EntryRecord> {
    let mut records = compact_fixture();
    records.push(content(4, "u2", "msg-3", "user"));
    records.push(op(
        5,
        "compact",
        json!({
            "from": "b1",
            "to": "u2",
            "with": [boundary("b2"), message("s2", "compact-summary-op-5", "user")],
        }),
    ));
    records.push(content(6, "u3", "msg-4", "user"));
    records
}

#[test]
fn keep_pre_compact_keeps_every_compacted_range() {
    // 每次压缩都不执行替换：压缩前的消息全在，边界与摘要插在各自压缩区间之后。
    let replayed = replay(
        &twice_compacted_fixture(),
        &ReplayOptions {
            keep_pre_compact: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        uuids(&replayed),
        ["u1", "a1", "b1", "s1", "u2", "b2", "s2", "u3"]
    );
    assert!(replayed.diagnostics.is_empty());
}

#[test]
fn keep_pre_compact_keeps_the_tail_outside_the_compacted_range() {
    // 定向压缩只覆盖前半段：边界与摘要插在区间之后，区间外的尾段顺序不变。
    let mut records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "a1", "msg-2", "assistant"),
        content(3, "u2", "msg-3", "user"),
        op(
            4,
            "compact",
            json!({
                "from": "u1",
                "to": "a1",
                "with": [boundary("b1"), message("s1", "compact-summary-op-4", "user")],
            }),
        ),
    ];
    records.push(content(5, "u3", "msg-4", "user"));
    let replayed = replay(
        &records,
        &ReplayOptions {
            keep_pre_compact: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(uuids(&replayed), ["u1", "a1", "b1", "s1", "u2", "u3"]);
}

#[test]
fn second_compact_applies_to_the_current_view() {
    let mut records = compact_fixture();
    records.push(content(4, "u2", "msg-3", "user"));
    records.push(op(
        5,
        "compact",
        json!({
            "from": "s1",
            "to": "u2",
            "with": [message("s2", "compact-summary-op-5", "user")],
        }),
    ));
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(uuids(&replayed), ["b1", "s2"]);
    assert_eq!(last_compact_index(&records), Some(5));
}

#[test]
fn compact_without_range_endpoints_appends_the_boundary_and_summary() {
    // 分叉转录以一条去掉区间端点的 compact op 开头：没有区间可替换，按追加处理。
    let records = vec![
        header(),
        op(
            3,
            "compact",
            json!({"with": [
                boundary("b1"),
                message("s1", "compact-summary-op-3", "user"),
            ]}),
        ),
        content(4, "u3", "msg-3", "user"),
    ];

    let replayed = replay(&records, &ReplayOptions::default()).unwrap();

    assert_eq!(uuids(&replayed), ["b1", "s1", "u3"]);
    assert!(replayed.diagnostics.is_empty());
}

// ---------- 历史视图 ----------

#[test]
fn history_view_returns_all_content_and_inline_entries() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        op(2, "delete", json!({"from": "u1", "to": "u1"})),
        op(
            3,
            "insert",
            json!({"with": [message("x1", "msg-x", "user")]}),
        ),
    ];
    let replayed = replay(
        &records,
        &ReplayOptions {
            keep_dead_branches: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-x"]);
}

#[test]
fn keep_all_leaves_behaves_like_history_view() {
    let replayed = replay(
        &plain(),
        &ReplayOptions {
            keep_all_leaves: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-2", "msg-3"]);
}

// ---------- 内联条目错误 ----------

#[test]
fn invalid_inline_entry_is_dropped_and_op_still_applies() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        op(
            2,
            "insert",
            json!({"with": [
                {"type": "user", "message": {"id": "msg-x"}},
                message("ok1", "msg-ok", "user")
            ]}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1", "msg-ok"]);
    assert_eq!(replayed.diagnostics.len(), 1);
}

#[test]
fn inline_entries_share_the_op_revision() {
    let replayed = replay(&compact_fixture(), &ReplayOptions::default()).unwrap();
    assert!(replayed.records.iter().all(|record| record.revision == 3));
}

#[test]
fn inline_attachment_entry_is_materialized_from_its_top_level_payload() {
    // 写入形态的附件条目：提供方类型在顶层 `subtype`，载荷在顶层 `content`；内联条目未经 null
    // 剥离，残留的 `message: null` 不能干扰「带载荷」的判定。
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        op(
            2,
            "insert",
            json!({"with": [
                {"type": "attachment", "uuid": "a1", "timestamp": "2026-01-01T00:00:03Z",
                 "subtype": "date_change", "content": "2026-12-08",
                 "message": null}
            ]}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert!(
        replayed.diagnostics.is_empty(),
        "{:?}",
        replayed.diagnostics
    );
    assert_eq!(replayed.records.len(), 2);
    assert_eq!(replayed.records[1].entry["type"], "attachment");
    assert_eq!(replayed.records[1].entry["uuid"], "a1");
    assert_eq!(replayed.records[1].entry["subtype"], "date_change");
    assert_eq!(replayed.records[1].entry["content"], "2026-12-08");
}

#[test]
fn inline_attachment_entry_without_payload_is_dropped() {
    // 内联条目未经 null 剥离：`content` 为 null 与键缺失等价，都算没有载荷。
    let records = vec![
        header(),
        op(
            1,
            "insert",
            json!({"with": [
                {"type": "attachment", "uuid": "a1", "timestamp": "2026-01-01T00:00:03Z",
                 "subtype": "date_change", "content": null}
            ]}),
        ),
        op(
            2,
            "insert",
            json!({"with": [
                {"type": "attachment", "uuid": "a2", "timestamp": "2026-01-01T00:00:03Z",
                 "content": "2026-12-08"}
            ]}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert!(replayed.records.is_empty());
    // 没有载荷、没有提供方类型各记一条诊断。
    assert_eq!(replayed.diagnostics.len(), 2);
}

#[test]
fn unparsable_op_is_skipped_with_a_diagnostic() {
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        record(
            2,
            json!({"type": "op", "uuid": "op-2", "timestamp": "2026-01-01T00:00:02Z",
                   "op": {"kind": "unknown"}}),
        ),
    ];
    let replayed = replay(&records, &ReplayOptions::default()).unwrap();
    assert_eq!(ids(&replayed), ["msg-1"]);
    assert_eq!(replayed.diagnostics.len(), 1);
}

// ---------- fork 片段：从压缩边界开始 ----------

#[test]
fn fork_tail_starts_at_the_compact_boundary_and_keeps_the_summary() {
    // [u1 u2] 被压缩成 [边界, 摘要]；边界之后还有一条消息。
    let boundary_and_summary = vec![boundary("b1"), message("s1", "summary-1", "user")];
    let records = vec![
        header(),
        content(1, "u1", "msg-1", "user"),
        content(2, "u2", "msg-2", "user"),
        op(
            3,
            "compact",
            json!({
                "from": "u1",
                "to": "u2",
                "with": boundary_and_summary,
            }),
        ),
        content(4, "u3", "msg-3", "user"),
    ];
    let tail = fork_tail_from_compact(&records);
    let tail_uuids: Vec<&str> = tail
        .iter()
        .filter_map(|record| record.entry.get("uuid").and_then(Value::as_str))
        .collect();
    assert_eq!(
        tail_uuids,
        ["op-3", "u3"],
        "边界 op 原样保留（边界与摘要内联在 with 里），压缩前的记录被丢掉，边界之后的记录原样保留"
    );
    let head = &tail[0].entry;
    let op = head.get("op").expect("首条记录是 compact op");
    assert_eq!(
        op.get("with").and_then(Value::as_array).map(Vec::as_slice),
        Some(boundary_and_summary.as_slice()),
        "边界与摘要仍内联在 op 里"
    );
    assert!(
        op.get("from").is_none() && op.get("to").is_none(),
        "源会话的区间端点不带进新转录"
    );
    assert_eq!(
        tail.iter()
            .map(|record| record.revision)
            .collect::<Vec<_>>(),
        [3, 4],
        "边界 op 与边界之后的记录沿用源会话修订号"
    );

    // 复制出来的片段自洽：文件首条 op 没有区间端点，按「只追加」重放，得到
    // 「边界 + 摘要 + 之后的消息」。这里再用 `keep_pre_compact` 走一遍，结果相同。
    let mut spliced = vec![header()];
    spliced.extend(tail);
    let replayed = replay(
        &spliced,
        &ReplayOptions {
            keep_pre_compact: true,
            ..ReplayOptions::default()
        },
    )
    .unwrap();
    assert_eq!(uuids(&replayed), ["b1", "s1", "u3"]);
    assert!(
        replayed.diagnostics.is_empty(),
        "不再有「区间端点不在视图里」的诊断"
    );
}

#[test]
fn fork_tail_without_a_compact_boundary_is_the_whole_transcript() {
    let records = vec![header(), content(1, "u1", "msg-1", "user")];
    let tail = fork_tail_from_compact(&records);
    assert_eq!(tail.len(), records.len(), "没有压缩时原样返回");
}
