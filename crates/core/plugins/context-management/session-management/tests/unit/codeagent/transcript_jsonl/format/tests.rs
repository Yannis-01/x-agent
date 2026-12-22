use super::*;
use context_management_contracts::transcript::EntryTypeExt;
use serde_json::json;
use std::collections::HashSet;

/// 固定参考时刻：2024-03-01T10:30:00Z 的 epoch 毫秒。
const REF_MILLIS: u64 = 1_709_289_000_000;

/// 用字面量拼出仅含 `type` / `subtype` 的条目，不经过被测常量。
fn entry_of(disk_type: &str, subtype: Option<&str>) -> EntryValue {
    let mut value = json!({ "type": disk_type });
    if let Some(subtype) = subtype {
        value["subtype"] = json!(subtype);
    }
    value
}

#[test]
fn disk_field_names_match_transcript_format() {
    assert_eq!(TYPE, "type");
    assert_eq!(SUBTYPE, "subtype");
    assert_eq!(UUID, "uuid");
    assert_eq!(PARENT_UUID, "parentUuid");
    assert_eq!(LOGICAL_PARENT_UUID, "logicalParentUuid");
    assert_eq!(TIMESTAMP, "timestamp");
    assert_eq!(IS_SIDECHAIN, "isSidechain");
    assert_eq!(AGENT_ID, "agentId");
    assert_eq!(IS_META, "isMeta");
    assert_eq!(SESSION_ID, "sessionId");
    assert_eq!(MESSAGE, "message");
}

#[test]
fn split_lines_keeps_multibyte_utf8_intact_and_reports_partial_tail() {
    let (lines, partial) = split_lines(b"{\"a\":\"\xe4\xb8\xad\"}\n{par");
    // 只返回以 `\n` 结尾的完整行；末尾半行被丢弃，由标志报告。
    assert_eq!(lines, vec!["{\"a\":\"中\"}".as_bytes()]);
    assert!(partial);
}

#[test]
fn split_lines_input_ending_with_newline_has_no_partial() {
    assert_eq!(
        split_lines(b"a\nb\n"),
        (vec![b"a".as_slice(), b"b".as_slice()], false)
    );
}

#[test]
fn split_lines_strips_carriage_returns() {
    let (lines, partial) = split_lines(b"a\r\nb\r\n");
    assert_eq!(lines, vec![b"a".as_slice(), b"b".as_slice()]);
    assert!(!partial);
    // 末尾半行整体丢弃，不会作为残缺行泄出。
    let (lines, partial) = split_lines(b"a\r\nb\r");
    assert_eq!(lines, vec![b"a".as_slice()]);
    assert!(partial);
}

#[test]
fn split_lines_preserves_empty_lines_and_handles_empty_input() {
    assert_eq!(split_lines(b""), (Vec::new(), false));
    assert_eq!(split_lines(b"\n"), (vec![b"".as_slice()], false));
    assert_eq!(
        split_lines(b"a\n\nb\n"),
        (
            vec![b"a".as_slice(), b"".as_slice(), b"b".as_slice()],
            false
        )
    );
    // 只剥离行尾的一个 `\r`（CRLF）；行内与多余 `\r` 原样保留。
    assert_eq!(
        split_lines(b"a\r\r\n\rb\n"),
        (vec![b"a\r".as_slice(), b"\rb".as_slice()], false)
    );
}

#[test]
fn parse_record_skips_invalid_json_and_unknown_type() {
    assert!(parse_record(b"not json", 7).is_none());
    assert!(parse_record(br#"{"type":"nope"}"#, 7).is_none());

    let line = br#"{"type":"user","uuid":"u1","timestamp":"2024-03-01T10:30:00.123Z"}"#;
    let record = parse_record(line, 7).expect("user entry parses");
    assert_eq!(record.revision, 7);
    assert_eq!(record.operation_id, None);
    assert_eq!(record.created_at, REF_MILLIS + 123);
    assert_eq!(
        record.entry,
        json!({"type":"user","uuid":"u1","timestamp":"2024-03-01T10:30:00.123Z"})
    );

    // 内部修订号覆盖调用方传入的行号，并从对外条目中剥离。
    let line = br#"{"type":"user","uuid":"u2","revision":42}"#;
    let record = parse_record(line, 0).expect("user entry with internal revision parses");
    assert_eq!(record.revision, 42);
    assert!(record.entry.get("revision").is_none());

    // 内部累积消息数同样剥离；专用解析函数能把它取出来，非无符号整数按缺失处理。
    let line = br#"{"type":"user","uuid":"u3","msg_count":7}"#;
    let (record, message_count) = parse_record_with_message_count(line, 0).unwrap();
    assert_eq!(message_count, Some(7));
    assert!(record.entry.get("msg_count").is_none());
    assert_eq!(
        parse_record_with_message_count(br#"{"type":"user","uuid":"u4","msg_count":"7"}"#, 0)
            .unwrap()
            .1,
        None
    );

    // 修订号原样透传，不做任何换算。
    let record = parse_record(br#"{"type":"assistant"}"#, Revision::MAX).unwrap();
    assert_eq!(record.revision, Revision::MAX);
}

#[test]
fn parse_record_rejects_non_objects_blank_lines_and_trailing_garbage() {
    for line in [
        b"[]".as_slice(),
        b"[1,2]",
        b"\"text\"",
        b"null",
        b"42",
        b"",
        b"   \t",
        b"{\"type\":\"user\"} trailing",
        b"{par",
    ] {
        assert!(parse_record(line, 1).is_none(), "{line:?}");
    }
}

#[test]
fn parse_record_defaults_created_at_to_zero_without_a_usable_timestamp() {
    for line in [
        br#"{"type":"user"}"#.as_slice(),
        br#"{"type":"user","timestamp":null}"#,
        br#"{"type":"user","timestamp":1709289000123}"#,
        br#"{"type":"user","timestamp":"yesterday"}"#,
    ] {
        let record = parse_record(line, 0).expect("the entry itself is valid");
        assert_eq!(record.created_at, 0, "{line:?}");
        assert_eq!(record.revision, 0);
    }
}

#[test]
fn normalize_entry_strips_only_top_level_nulls() {
    let normalized = normalize_entry(json!({"uuid": null, "message": {"x": null}, "type": "user"}));
    assert_eq!(normalized, json!({"message": {"x": null}, "type": "user"}));
    assert!(normalized.get("uuid").is_none());
    assert_eq!(normalized["message"]["x"], Value::Null);

    // 只剥 null：false / 0 / 空串 / 含 null 的数组全部保留。
    let normalized =
        normalize_entry(json!({"f": false, "z": 0, "e": "", "a": [null, 1], "n": null}));
    assert_eq!(
        normalized,
        json!({"f": false, "z": 0, "e": "", "a": [null, 1]})
    );
}

#[test]
fn normalize_entry_returns_non_objects_unchanged() {
    for value in [
        json!(null),
        json!(1),
        json!("s"),
        json!([null, {"k": null}]),
    ] {
        assert_eq!(normalize_entry(value.clone()), value);
    }
}

#[test]
fn entry_type_classifies_system_subtypes() {
    assert_eq!(
        entry_type(&json!({"type":"system","subtype":"revert_boundary"})),
        Some(EntryType::RevertBoundary)
    );
    assert_eq!(
        entry_type(&json!({"type":"system"})),
        Some(EntryType::TranscriptMessage)
    );
    assert_eq!(
        entry_type(&json!({"type":"custom-title"})),
        Some(EntryType::CustomTitle)
    );
}

#[test]
fn entry_type_treats_missing_or_non_string_subtype_as_absent() {
    for value in [
        json!({"type":"system"}),
        json!({"type":"system","subtype":null}),
        json!({"type":"system","subtype":7}),
    ] {
        assert_eq!(
            entry_type(&value),
            Some(EntryType::TranscriptMessage),
            "{value}"
        );
    }
    // type 不是字符串、缺失，或值本身不是对象：无法分类。
    for value in [json!({"type":7}), json!({}), json!("user"), Value::Null] {
        assert_eq!(entry_type(&value), None, "{value}");
    }
}

#[test]
fn entry_type_from_disk_maps_every_variant_in_order() {
    // 每个 EntryType 变体恰好一行，共 27 行。
    let every_variant: &[(&str, Option<&str>, EntryType)] = &[
        ("user", None, EntryType::TranscriptMessage),
        ("system", Some("revert_boundary"), EntryType::RevertBoundary),
        (
            "system",
            Some("compact_boundary"),
            EntryType::CompactBoundary,
        ),
        (
            "attachment",
            Some("metadata-change/cwd"),
            EntryType::MetadataChanged,
        ),
        ("summary", None, EntryType::Summary),
        ("custom-title", None, EntryType::CustomTitle),
        ("ai-title", None, EntryType::AiTitle),
        ("last-prompt", None, EntryType::LastPrompt),
        ("first-prompt", None, EntryType::FirstPrompt),
        ("task-summary", None, EntryType::TaskSummary),
        ("tag", None, EntryType::Tag),
        ("agent-name", None, EntryType::AgentName),
        ("agent-color", None, EntryType::AgentColor),
        ("agent-setting", None, EntryType::AgentSetting),
        ("pr-link", None, EntryType::PrLink),
        (
            "file-history-snapshot",
            None,
            EntryType::FileHistorySnapshot,
        ),
        ("attribution-snapshot", None, EntryType::AttributionSnapshot),
        ("queue-operation", None, EntryType::QueueOperation),
        ("inference-metrics", None, EntryType::InferenceMetrics),
        ("mode", None, EntryType::Mode),
        ("worktree-state", None, EntryType::WorktreeState),
        ("content-replacement", None, EntryType::ContentReplacement),
        ("thread-goal", None, EntryType::ThreadGoal),
        (
            "pending-goal-replacement",
            None,
            EntryType::PendingGoalReplacement,
        ),
        ("session-metadata", None, EntryType::SessionMetadata),
        (
            "session-tokens-accumulated",
            None,
            EntryType::SessionTokensAccumulated,
        ),
        ("progress", None, EntryType::LegacyProgress),
    ];
    let covered: HashSet<EntryType> = every_variant.iter().map(|(_, _, kind)| *kind).collect();
    assert_eq!(covered.len(), 27);

    for (disk_type, subtype, expected) in every_variant {
        assert_eq!(
            EntryType::from_disk(disk_type, *subtype),
            Some(*expected),
            "from_disk({disk_type:?}, {subtype:?})"
        );
        assert_eq!(
            entry_type(&entry_of(disk_type, *subtype)),
            Some(*expected),
            "entry_type({disk_type:?}, {subtype:?})"
        );
    }

    // 顺序敏感：上面两行 system 边界若排在 system 兜底之后会变成 TranscriptMessage，
    // 而兜底只覆盖 system，不吞未知 type；消息类的 subtype 不参与分类。
    for (disk_type, subtype, expected) in [
        ("system", None, Some(EntryType::TranscriptMessage)),
        ("system", Some("other"), Some(EntryType::TranscriptMessage)),
        ("user", Some("x"), Some(EntryType::TranscriptMessage)),
        ("assistant", None, Some(EntryType::TranscriptMessage)),
        ("attachment", None, Some(EntryType::TranscriptMessage)),
        (
            "attachment",
            Some("metadata-change/cwd"),
            Some(EntryType::MetadataChanged),
        ),
        ("system", Some("metadata_changed"), None),
        ("nope", None, None),
    ] {
        assert_eq!(
            EntryType::from_disk(disk_type, subtype),
            expected,
            "from_disk({disk_type:?}, {subtype:?})"
        );
        assert_eq!(
            entry_type(&entry_of(disk_type, subtype)),
            expected,
            "entry_type({disk_type:?}, {subtype:?})"
        );
    }
}

#[test]
fn entry_timestamp_millis_reads_the_timestamp_field() {
    assert_eq!(
        entry_timestamp_millis(&json!({"timestamp":"2024-03-01T10:30:00Z"})),
        Some(REF_MILLIS)
    );
    for value in [
        json!({}),
        json!({"timestamp": null}),
        json!({"timestamp": 1_709_289_000_000_u64}),
        json!({"timestamp": "yesterday"}),
        json!("2024-03-01T10:30:00Z"),
    ] {
        assert_eq!(entry_timestamp_millis(&value), None, "{value}");
    }
}

#[test]
fn encode_line_is_compact_and_newline_terminated() {
    let value = json!({"b": [1, 2], "a": "x", "中": "文"});
    let line = encode_line(&value);
    assert_eq!(line.last(), Some(&b'\n'));
    let body = &line[..line.len() - 1];
    // 紧凑：没有空白填充；非 ASCII 原样 UTF-8，不做 \u 转义。
    assert!(!body.contains(&b' ') && !body.contains(&b'\n') && !body.contains(&b'\t'));
    assert!(body.windows(3).any(|window| window == "中".as_bytes()));
    assert!(!body.contains(&b'\\'));
    assert_eq!(serde_json::from_slice::<EntryValue>(body).unwrap(), value);
}

#[test]
fn encode_line_round_trips_through_parse_record() {
    let value = json!({
        "type": "assistant",
        "uuid": "u1",
        "parentUuid": null,
        "timestamp": "2024-03-01T10:30:00.123Z",
        "message": {"content": "你好"},
    });
    let line = encode_line(&normalize_entry(value));
    assert_eq!(line.last(), Some(&b'\n'));

    let record = parse_record(&line, 42).expect("encoded line parses back");
    assert_eq!(record.revision, 42);
    assert_eq!(record.created_at, REF_MILLIS + 123);
    // 顶层 null 已被 normalize_entry 剥掉，落盘行与读回条目一致。
    assert_eq!(
        record.entry,
        json!({
            "type": "assistant",
            "uuid": "u1",
            "timestamp": "2024-03-01T10:30:00.123Z",
            "message": {"content": "你好"},
        })
    );
}

#[test]
fn encode_line_leads_with_type_subtype_uuid_timestamp_and_keeps_the_rest_sorted() {
    // 顶层键序：type → subtype（有则第二）→ uuid → timestamp，其余键保持字节序；嵌套对象不动。
    let value = json!({
        "version": "1",
        "timestamp": "2024-03-01T10:30:00.123Z",
        "message": {"content": "你好"},
        "uuid": "u1",
        "type": "system",
        "revision": 7,
        "cwd": "/w",
        "subtype": "compact_boundary",
    });
    assert_eq!(
        String::from_utf8(encode_line(&value)).unwrap(),
        concat!(
            r#"{"type":"system","subtype":"compact_boundary","uuid":"u1","#,
            r#""timestamp":"2024-03-01T10:30:00.123Z","revision":7,"cwd":"/w","#,
            r#""message":{"content":"你好"},"version":"1"}"#,
            "\n",
        )
    );
}

#[test]
fn encode_line_skips_absent_leading_keys() {
    // 没有 subtype：type → uuid → timestamp 直接衔接其余键。
    let value = json!({"type": "user", "b": 1, "uuid": "u1", "timestamp": "t", "a": 2});
    assert_eq!(
        String::from_utf8(encode_line(&value)).unwrap(),
        "{\"type\":\"user\",\"uuid\":\"u1\",\"timestamp\":\"t\",\"a\":2,\"b\":1}\n"
    );
    // 引导键一个都没有：与按键名排序的原有输出完全一致。
    let value = json!({"b": 1, "a": 2});
    assert_eq!(
        String::from_utf8(encode_line(&value)).unwrap(),
        "{\"a\":2,\"b\":1}\n"
    );
}

#[test]
fn encode_line_serializes_non_objects_as_is() {
    for value in [json!(null), json!("s"), json!(7), json!([1, {"k": null}])] {
        let mut expected = serde_json::to_vec(&value).unwrap();
        expected.push(b'\n');
        assert_eq!(encode_line(&value), expected);
    }
}

#[test]
fn branch_pointer_line_is_a_first_class_record() {
    // 分支基线指针是 v2 的合法行：分类、载荷解析与落盘编码各走一条路径。
    let value = branch_entry("11111111-1111-4111-8111-111111111111", 7);
    assert_eq!(record_kind(&value), Some(RecordKind::Branch));
    assert_eq!(
        branch_head(&value),
        Some(BranchHead {
            parent_session_id: "11111111-1111-4111-8111-111111111111".to_owned(),
            parent_revision: 7,
        })
    );
    assert_eq!(
        String::from_utf8(encode_line(&value)).unwrap(),
        "{\"type\":\"branch\",\"format\":2,\"parentRevision\":7,\"parentSessionId\":\"11111111-1111-4111-8111-111111111111\"}\n"
    );
    // 普通条目不是指针；指针缺字段时解析为 None。
    assert_eq!(branch_head(&json!({"type": "user", "uuid": "u1"})), None);
    assert_eq!(
        branch_head(&json!({"type": "branch", "parentSessionId": "x"})),
        None
    );
    // 分类先于契约层：`branch` 不是 EntryType，若漏分类整行会被丢弃。
    assert!(
        parse_record(
            br#"{"type":"branch","parentSessionId":"x","parentRevision":1}"#,
            5
        )
        .is_some(),
        "分支指针行必须能解析成记录"
    );
}

// ---- 行内顶层判别（不解析 JSON） ----

#[test]
fn scan_line_tags_reads_top_level_type_subtype_and_revision() {
    let user =
        br#"{"type":"user","uuid":"u-1","revision":3,"message":{"role":"user","content":"x"}}"#;
    assert_eq!(
        scan_line_tags(user),
        Some(LineTags {
            entry_type: Some(EntryType::TranscriptMessage),
            has_inline_revision: true,
        })
    );

    let init = br#"{"type":"system","subtype":"init","revision":0}"#;
    assert_eq!(
        scan_line_tags(init),
        Some(LineTags {
            entry_type: Some(EntryType::SessionInit),
            has_inline_revision: true,
        })
    );

    // 旧格式没有行内修订号。
    let legacy = br#"{"type":"user","message":{"role":"user","content":"x"}}"#;
    assert_eq!(
        scan_line_tags(legacy),
        Some(LineTags {
            entry_type: Some(EntryType::TranscriptMessage),
            has_inline_revision: false,
        })
    );

    // 顶层与嵌套同名键：只看顶层 `type` / `message.type` 不参与判别。
    let nested = br#"{"message":{"type":"summary"},"revision":1,"type":"user"}"#;
    assert_eq!(
        scan_line_tags(nested),
        Some(LineTags {
            entry_type: Some(EntryType::TranscriptMessage),
            has_inline_revision: true,
        })
    );
}

#[test]
fn scan_line_tags_agrees_with_entry_type_for_plain_lines() {
    let cases = [
        r#"{"type":"user","revision":0}"#,
        r#"{"type":"assistant","revision":0}"#,
        r#"{"type":"system","subtype":"compact_boundary","revision":0}"#,
        r#"{"type":"system","subtype":"revert_boundary","revision":0}"#,
        r#"{"type":"operation","subtype":"replace","revision":0}"#,
        r#"{"type":"summary","revision":0}"#,
        r#"{"type":"file-history-snapshot","revision":0}"#,
        r#"{"type":"custom-title","revision":0}"#,
    ];
    for line in cases {
        let value: EntryValue = serde_json::from_str(line).unwrap();
        let expected = entry_type(&value);
        let tags = scan_line_tags(line.as_bytes()).expect("plain line must be scannable");
        assert_eq!(tags.entry_type, expected, "{line}");
    }
}

#[test]
fn scan_line_tags_bails_out_to_full_parse_when_unsure() {
    // 键或值含转义、重复键、尾随内容、非对象：交给完整解析。
    assert!(scan_line_tags(br#"{"type":"u\u0073er","revision":0}"#).is_none());
    assert!(scan_line_tags(br#"{"type":"user","type":"summary","revision":0}"#).is_none());
    assert!(scan_line_tags(br#"{"type":"user","revision":0} extra"#).is_none());
    assert!(scan_line_tags(br#"{"type":"user","revision":0"#).is_none());
    assert!(scan_line_tags(b"not json").is_none());

    // 行内修订号不是无符号整数时按「没有行内修订号」处理（解析会回退到按条数编号）。
    for line in [
        br#"{"type":"user","revision":"3"}"#.as_slice(),
        br#"{"type":"user","revision":1.5}"#.as_slice(),
        br#"{"type":"user","revision":-1}"#.as_slice(),
        br#"{"type":"user","revision":null}"#.as_slice(),
    ] {
        let tags = scan_line_tags(line).expect("line is scannable");
        assert!(
            !tags.has_inline_revision,
            "{}",
            String::from_utf8_lossy(line)
        );
    }

    // 空白与换页不敏感。
    let spaced = br#" { "type" : "user" , "revision" : 7 , "message" : { "type" : "summary" } } "#;
    let tags = scan_line_tags(spaced).unwrap();
    assert_eq!(tags.entry_type, Some(EntryType::TranscriptMessage));
    assert!(tags.has_inline_revision);
}

#[test]
fn scan_line_type_prefix_matches_full_scan_for_common_shapes() {
    let lines = [
        br#"{"type":"user","uuid":"u","revision":1}"#.as_slice(),
        br#"{"type":"assistant","uuid":"a","revision":2}"#.as_slice(),
        br#"{"type":"attachment","message":{"type":"image"},"revision":3}"#.as_slice(),
        br#"{"type":"system","subtype":"init","revision":0}"#.as_slice(),
        br#"{"type":"attachment","subtype":"metadata-change/cwd","isMute":true,"revision":4}"#
            .as_slice(),
        br#"{"type":"system","subtype":"metadata_changed","revision":4}"#.as_slice(),
        br#"{"type":"summary","revision":5}"#.as_slice(),
        br#"{"type":"operation","subtype":"replace","revision":6}"#.as_slice(),
    ];
    for line in lines {
        let tags = scan_line_tags(line).expect("line is scannable");
        assert_eq!(
            scan_line_type_prefix(line).flatten(),
            tags.entry_type,
            "{}",
            String::from_utf8_lossy(line)
        );
    }
    // 非写入端键序、转义键、非对象：交回完整扫描。
    assert!(scan_line_type_prefix(br#"{"uuid":"u","type":"user"}"#).is_none());
    assert!(scan_line_type_prefix(br#"{"\u0074ype":"user"}"#).is_none());
    assert!(scan_line_type_prefix(b"not json").is_none());
}

#[test]
fn parse_record_prefers_modern_revision_and_strips_both_internal_keys() {
    let record = parse_record(
        br#"{"type":"user","uuid":"u","_codeagentRevision":4,"revision":7,"msg_count":1}"#,
        99,
    )
    .expect("record");
    assert_eq!(record.revision, 7);
    assert!(
        !record
            .entry
            .as_object()
            .unwrap()
            .contains_key(INTERNAL_REVISION)
    );
    assert!(
        !record
            .entry
            .as_object()
            .unwrap()
            .contains_key(LEGACY_INTERNAL_REVISION)
    );
    assert!(
        !record
            .entry
            .as_object()
            .unwrap()
            .contains_key(INTERNAL_MESSAGE_COUNT)
    );

    let legacy = parse_record(
        br#"{"type":"user","uuid":"u2","revision":null,"_codeagentRevision":8}"#,
        99,
    )
    .expect("legacy record");
    assert_eq!(legacy.revision, 8);
}

#[test]
fn scan_line_tags_accepts_mixed_revision_keys() {
    let tags = scan_line_tags(br#"{"type":"user","uuid":"u","_codeagentRevision":4,"revision":7}"#)
        .expect("mixed revision line");
    assert!(tags.has_inline_revision);
}

#[test]
fn scan_line_tags_rejects_out_of_range_inline_revision() {
    // 超出 u64 的数字串与完整解析的 `as_u64()` 同口径：不算有效行内修订号。
    let tags = scan_line_tags(br#"{"type":"user","revision":18446744073709551616}"#).expect("line");
    assert!(!tags.has_inline_revision);
    let tags = scan_line_tags(br#"{"type":"user","_codeagentRevision":18446744073709551616}"#)
        .expect("legacy line");
    assert!(!tags.has_inline_revision);
    // u64 上限本身有效。
    let tags = scan_line_tags(br#"{"type":"user","revision":18446744073709551615}"#).expect("line");
    assert!(tags.has_inline_revision);
    // 与完整解析结果一致。
    let record = parse_record(br#"{"type":"user","revision":18446744073709551616}"#, 3).unwrap();
    assert_eq!(record.revision, 3);
}