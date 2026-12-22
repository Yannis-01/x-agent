use super::*;
use crate::codeagent::transcript_jsonl::identity::identity_state_from_records;
use crate::codeagent::transcript_jsonl::load::load_from_disk;
use serde_json::json;
use std::path::PathBuf;

/// 写侧初始化扫描必须与旧实现（整读成 LoadedTranscript 后取字段）逐项一致。
fn assert_matches_loaded(path: &std::path::Path) {
    let loaded = load_from_disk(path);
    let init = scan_blocking(path);
    assert_eq!(init.format, loaded.format, "format mismatch");
    assert_eq!(init.branch, loaded.branch().cloned(), "branch mismatch");
    assert_eq!(init.read_failed, loaded.read_failed, "read_failed mismatch");
    assert_eq!(
        init.has_records,
        !loaded.records.is_empty(),
        "has_records mismatch"
    );
    assert_eq!(init.revision, loaded.revision(), "revision mismatch");
    let expected_messages = loaded.records.iter().fold(0_u64, |total, record| {
        total.saturating_add(entry_message_count(&record.entry))
    });
    assert_eq!(
        init.message_count, expected_messages,
        "message_count mismatch"
    );
    assert!(init.identity.is_empty(), "write init scan must stay lazy");
    assert!(!init.identity_loaded);
    if !loaded.records.is_empty() {
        assert!(init.bloom_loaded);
        for record in &loaded.records {
            if let Some(uuid) = record.entry.get("uuid").and_then(|value| value.as_str())
                && !uuid.is_empty()
            {
                assert!(
                    init.bloom.may_contain_uuid(uuid),
                    "bloom must include {uuid}"
                );
            }
        }
        assert!(
            !init
                .bloom
                .may_contain_uuid("missing-uuid-that-was-never-written")
        );
    }
    let with_identity = scan_blocking_impl(path, true);
    assert!(with_identity.identity_loaded || loaded.records.is_empty());
    assert_eq!(
        with_identity.identity,
        identity_state_from_records(&loaded.records),
        "identity mismatch"
    );
}

fn write(name: &str, lines: &[Vec<u8>]) -> PathBuf {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(line);
    }
    std::fs::write(&path, bytes).unwrap();
    // tempdir 会在 drop 时删除；把文件复制到独立临时路径，调用方负责清理。
    let keep =
        std::env::temp_dir().join(format!("write-init-test-{}-{}", std::process::id(), name));
    std::fs::copy(&path, &keep).unwrap();
    keep
}

fn encode(value: serde_json::Value) -> Vec<u8> {
    super::super::format::encode_line(&value)
}

#[test]
fn modern_transcript_matches_full_load() {
    let lines = vec![
        encode(json!({
            "type": "system",
            "subtype": "init",
            "uuid": "init",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "revision": 0,
            "format": 2,
            "cwd": "/w",
        })),
        encode(json!({
            "type": "user",
            "uuid": "u-1",
            "timestamp": "2026-01-01T00:00:01.000Z",
            "revision": 1,
            "message": {"role": "user", "content": "hi"},
        })),
        encode(json!({
            "type": "user",
            "uuid": "u-2",
            "timestamp": "2026-01-01T00:00:02.000Z",
            "revision": 4,
            "message": {"role": "user", "content": "there"},
        })),
        encode(json!({
            "type": "user",
            "uuid": "u-1",
            "timestamp": "2026-01-01T00:00:03.000Z",
            "revision": 5,
            "message": {"role": "user", "content": "duplicate uuid"},
        })),
        encode(json!({
            "type": "attachment",
            "subtype": "metadata-change/n",
            "isMute": true,
            "uuid": "m-1",
            "timestamp": "2026-01-01T00:00:04.000Z",
            "revision": 7,
            "plugin_name": "p",
            "name": "n",
            "value": "v",
        })),
        // 行首含带转义反斜杠的路径（Windows cwd），且修订号排在路径之后。
        b"{\"type\":\"user\",\"uuid\":\"u-3\",\"timestamp\":\"2026-01-01T00:00:05.000Z\",\"cwd\":\"D:\\\\work\\\\dir\",\"revision\":8,\"message\":{\"role\":\"user\",\"content\":\"win\"}}\n".to_vec(),
    ];
    let path = write("modern.jsonl", &lines);
    assert_matches_loaded(&path);
    let init = scan_blocking(&path);
    assert_eq!(init.revision, 9);
    assert_eq!(init.message_count, 4);
    assert_eq!(init.format, Some(2));
    let identity = scan_blocking_impl(&path, true).identity;
    assert_eq!(identity.get("u-1"), Some(1), "重复 uuid 取首个修订号");
    assert_eq!(identity.get("u-2"), Some(4));
    let _ = std::fs::remove_file(path);
}

#[test]
fn modern_line_with_escaped_path_uses_prefix_scan() {
    let line = b"{\"type\":\"user\",\"uuid\":\"u-9\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"D:\\\\work\",\"revision\":6,\"message\":{\"content\":\"x\"}}";
    let scanned = scan_modern_line(line).expect("writer-shaped line should take the fast path");
    assert_eq!(scanned.revision, 6);
    assert_eq!(scanned.uuid.as_deref(), Some("u-9"));
    // 没有行内修订号的旧行必须回退完整解析。
    assert!(
        scan_modern_line(b"{\"type\":\"user\",\"uuid\":\"u-9\",\"message\":{\"content\":\"x\"}}")
            .is_none()
    );
    // 分支指针与未知类别也必须回退完整解析。
    assert!(
        scan_modern_line(
            b"{\"type\":\"branch\",\"parentSessionId\":\"p\",\"parentRevision\":1,\"format\":2}"
        )
        .is_none()
    );
    assert!(scan_modern_line(b"{\"type\":\"unknown\",\"uuid\":\"u-9\",\"revision\":1}").is_none());
}

#[test]
fn legacy_lines_without_inline_revision_match_full_load() {
    let lines = vec![
        serde_json::to_vec(&json!({
            "type": "user",
            "uuid": "old-1",
            "timestamp": "2025-01-01T00:00:00.000Z",
            "format": 2,
            "message": {"content": "legacy"},
        }))
        .map(|mut line| {
            line.push(b'\n');
            line
        })
        .unwrap(),
        b"{\"type\":\"user\",\"uuid\":\"old-2\",\"message\":{\"content\":\"legacy 2\"}}\n".to_vec(),
        b"\n".to_vec(),
        b"not json\n".to_vec(),
        b"{\"type\":\"unknown-kind\",\"uuid\":\"x\"}\n".to_vec(),
        b"{\"type\":\"user\",\"uuid\":\"partial-tail\"}".to_vec(),
    ];
    let path = write("legacy.jsonl", &lines);
    assert_matches_loaded(&path);
    let init = scan_blocking(&path);
    assert_eq!(init.revision, 2);
    let identity = scan_blocking_impl(&path, true).identity;
    assert_eq!(identity.get("old-1"), Some(0));
    assert_eq!(identity.get("old-2"), Some(1));
    let _ = std::fs::remove_file(path);
}

#[test]
fn branch_pointer_and_modern_lines_match_full_load() {
    let lines = vec![
        encode(json!({
            "type": "branch",
            "format": 2,
            "parentSessionId": "parent",
            "parentRevision": 9,
        })),
        encode(json!({
            "type": "user",
            "uuid": "own-0",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "revision": 0,
            "message": {"role": "user", "content": "a"},
        })),
        encode(json!({
            "type": "user",
            "uuid": "own-1",
            "timestamp": "2026-01-01T00:00:01.000Z",
            "revision": 1,
            "message": {"role": "user", "content": "b"},
        })),
    ];
    let path = write("branch.jsonl", &lines);
    assert_matches_loaded(&path);
    let init = scan_blocking(&path);
    assert_eq!(init.branch.as_ref().map(|b| b.parent_revision), Some(9));
    assert_eq!(init.format, Some(2));
    let _ = std::fs::remove_file(path);
}

#[test]
fn empty_and_missing_files_match_full_load() {
    let path = write("empty.jsonl", &[]);
    assert_matches_loaded(&path);
    let init = scan_blocking(&path);
    assert!(!init.has_records);
    assert_eq!(init.revision, 0);
    let _ = std::fs::remove_file(&path);
    let missing = std::env::temp_dir().join(format!(
        "write-init-missing-{}-does-not-exist.jsonl",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&missing);
    assert_matches_loaded(&missing);
    let init = scan_blocking(&missing);
    assert!(!init.read_failed);
    assert!(!init.has_records);
}

#[test]
fn streaming_scan_matches_full_load_for_large_file() {
    let mut lines = Vec::new();
    lines.push(encode(json!({
        "type": "system",
        "subtype": "init",
        "uuid": "init",
        "format": 2,
        "cwd": "/w",
    })));
    // 每行约 1 KB，总计超过 5 MiB 的流式阈值，且行会跨 1 MiB 块边界。
    for index in 0usize..6000 {
        lines.push(encode(json!({
            "type": "user",
            "uuid": format!("u-{index}"),
            "timestamp": "2026-01-01T00:00:00.000Z",
            "revision": index as u64 + 1,
            "message": {"role": "user", "content": "x".repeat(800)},
        })));
    }
    let path = write("large.jsonl", &lines);
    assert_matches_loaded(&path);
    let init = scan_blocking(&path);
    assert_eq!(init.revision, 6001);
    // init 记录也有 uuid，所以索引比 user 条目多一条。
    assert_eq!(scan_blocking_impl(&path, true).identity.len(), 6001);
    let _ = std::fs::remove_file(path);
}

#[test]
fn mixed_revision_keys_prefer_modern_key_regardless_of_order() {
    // 旧键排在前、现代键排在后的双键记录：续号与 uuid 精确查找都要按现代键取值。
    let lines = vec![
        encode(json!({"type": "system", "subtype": "init", "uuid": "init", "format": 2})),
        b"{\"type\":\"user\",\"uuid\":\"u-1\",\"_codeagentRevision\":42,\"revision\":2,\"message\":{\"role\":\"user\",\"content\":\"a\"}}\n".to_vec(),
        b"{\"type\":\"user\",\"uuid\":\"u-2\",\"revision\":3,\"_codeagentRevision\":9,\"message\":{\"role\":\"user\",\"content\":\"b\"}}\n".to_vec(),
    ];
    let path = write("mixed-keys.jsonl", &lines);
    assert_matches_loaded(&path);
    let loaded = load_from_disk(&path);
    assert_eq!(loaded.records[1].revision, 2);
    assert_eq!(loaded.records[2].revision, 3);
    let init = scan_blocking(&path);
    assert_eq!(init.revision, 4, "续号不能按旧键 42 推进");
    let identity = scan_blocking_impl(&path, true).identity;
    assert_eq!(identity.get("u-1"), Some(2));
    assert_eq!(identity.get("u-2"), Some(3));
    let _ = std::fs::remove_file(path);
}

#[test]
fn branch_pointer_offsets_explicit_and_positional_revisions_alike() {
    // 分支文件：指针之后只有旧键的记录按显式值读取，再统一扣除指针占的一位；
    // 写侧续号起点必须与读取结果一致（都是 1），不能一个减一一个不减。
    let lines = vec![
        encode(json!({"type": "branch", "parentSessionId": "p", "parentRevision": 1, "format": 2})),
        b"{\"type\":\"user\",\"uuid\":\"u-1\",\"_codeagentRevision\":1,\"message\":{\"role\":\"user\",\"content\":\"a\"}}\n".to_vec(),
        b"{\"type\":\"user\",\"uuid\":\"u-2\",\"revision\":2,\"message\":{\"role\":\"user\",\"content\":\"b\"}}\n".to_vec(),
        b"{\"type\":\"user\",\"uuid\":\"u-3\",\"message\":{\"role\":\"user\",\"content\":\"no inline revision\"}}\n".to_vec(),
    ];
    let path = write("branch-mixed.jsonl", &lines);
    assert_matches_loaded(&path);
    let loaded = load_from_disk(&path);
    let revisions: Vec<_> = loaded.records.iter().map(|record| record.revision).collect();
    // 显式编号 1、2 原样保留；分支指针只影响位置编号（索引 3 → 位置 2），
    // 再与 max+1=3 取较大值 → 3。读到的编号与续号起点一致（MR906-017）。
    assert_eq!(revisions, vec![0, 1, 2, 3]);
    let init = scan_blocking(&path);
    assert_eq!(init.revision, 4);
    assert_eq!(init.branch.as_ref().map(|branch| branch.parent_revision), Some(1));
    let _ = std::fs::remove_file(path);
}

#[test]
fn positional_records_never_collide_with_prior_explicit_revisions() {
    // 显式修订号有空洞时，后面缺少行内修订号的记录按位置编号会与前一条重号；
    // 读取时至少取“已读最大修订号 + 1”，按修订号截取历史才不会多带一条。
    let lines = vec![
        encode(json!({"type": "system", "subtype": "init", "uuid": "init", "format": 2})),
        encode(json!({"type": "user", "uuid": "u-1", "revision": 0, "message": {"content": "a"}})),
        encode(json!({"type": "user", "uuid": "u-2", "revision": 5, "message": {"content": "b"}})),
        encode(json!({"type": "user", "uuid": "u-3", "message": {"content": "positional"}})),
        encode(json!({"type": "user", "uuid": "u-4", "message": {"content": "positional 2"}})),
    ];
    let path = write("holes.jsonl", &lines);
    assert_matches_loaded(&path);
    let loaded = load_from_disk(&path);
    let revisions: Vec<_> = loaded.records.iter().map(|record| record.revision).collect();
    // 首条位置编号（init）与后一条显式编号 0 重号，补号为 1；显式编号 0、5 原样保留（MR906-016）。
    assert_eq!(revisions, vec![1, 0, 5, 6, 7]);
    let init = scan_blocking(&path);
    assert_eq!(init.revision, 8);

    let _ = std::fs::remove_file(path);
}

#[test]
fn branch_gap_then_positional_keeps_explicit_and_advances_append_cursor() {
    // MR906-017：分支文件里显式编号跳号（1、2 后接 9），再接无编号记录；
    // 显式编号原样保留，位置编号只扣除指针位并与 max+1 取较大值，续号起点大于所有已落盘编号。
    let lines = vec![
        encode(json!({"type": "branch", "parentSessionId": "p", "parentRevision": 1, "format": 2})),
        b"{\"type\":\"user\",\"uuid\":\"u-1\",\"revision\":1,\"message\":{\"content\":\"a\"}}\n".to_vec(),
        b"{\"type\":\"user\",\"uuid\":\"u-2\",\"revision\":2,\"message\":{\"content\":\"b\"}}\n".to_vec(),
        b"{\"type\":\"user\",\"uuid\":\"u-3\",\"revision\":9,\"message\":{\"content\":\"gap\"}}\n".to_vec(),
        b"{\"type\":\"user\",\"uuid\":\"u-4\",\"message\":{\"content\":\"positional\"}}\n".to_vec(),
    ];
    let path = write("branch-gap.jsonl", &lines);
    assert_matches_loaded(&path);
    let loaded = load_from_disk(&path);
    let revisions: Vec<_> = loaded.records.iter().map(|record| record.revision).collect();
    // 指针 0；显式 1、2、9 不扣位；位置编号 = max(索引 4 − 1 = 3, 9 + 1) = 10。
    assert_eq!(revisions, vec![0, 1, 2, 9, 10]);
    let init = scan_blocking(&path);
    assert_eq!(init.revision, 11);
    let _ = std::fs::remove_file(path);
}