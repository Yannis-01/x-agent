use super::*;
use crate::support::{assistant_message, message, user_message};
use context_management_contracts::session::{Message, MessageBlock};
use std::fs;
use std::path::PathBuf;

fn temp_swap_dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let swap = dir.path().join("swap");
    (dir, swap)
}

fn swap_files(swap_dir: &std::path::Path) -> usize {
    fs::read_dir(swap_dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "swap"))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn insert_and_load_roundtrip() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::new(swap_dir, DEFAULT_SWAP_RAM_BUDGET_BYTES);
    let user = user_message("u-1", "hello");
    let assistant = assistant_message("a-1", "world");
    let tool = message(
        "tool-1",
        Message::Tool,
        vec![MessageBlock::ToolResult {
            tool_use_id: context_management_contracts::ToolCallId::new("call-1"),
            content: serde_json::json!("ok"),
            is_error: false,
        }],
    );

    let u = store.insert(&user, SlotKind::Transcript).unwrap();
    let a = store.insert(&assistant, SlotKind::Transcript).unwrap();
    let t = store.insert(&tool, SlotKind::Inline).unwrap();
    for (slot, original) in [(u, &user), (a, &assistant), (t, &tool)] {
        let loaded = store.load(slot).unwrap();
        assert_eq!(format!("{loaded:?}"), format!("{original:?}"));
        let meta = store.slot_meta(slot).unwrap();
        assert_eq!(
            meta.kind,
            if slot == t {
                SlotKind::Inline
            } else {
                SlotKind::Transcript
            }
        );
        assert_eq!(meta.flags, SlotFlags::from_message(original));
        assert_eq!(
            meta.flags.has_tool_result(),
            matches!(original, Message::Tool(_))
        );
    }
    let meta = store.slot_meta(t).unwrap();
    assert_eq!(meta.flags.has_tool_result(), true);
    assert_eq!(store.load_many(&[u, a, t]).unwrap().len(), 3);
}

#[test]
fn pages_roll_over_at_page_size() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir, 1_000_000, 2048);
    let big = user_message("big", &"x".repeat(512));
    let big_slot = store.insert(&big, SlotKind::Transcript).unwrap();
    assert_eq!(store.load(big_slot).unwrap().head().id.0, "big");
    for index in 0..80 {
        let slot = store
            .insert(
                &user_message(&format!("u-{index}"), &"y".repeat(32)),
                SlotKind::Transcript,
            )
            .unwrap();
        assert_eq!(store.load(slot).unwrap().head().id.0, format!("u-{index}"));
    }
    assert!(store.page_count() > 1);
    assert!(store.page_count() < store.slot_count());
}

#[test]
fn cold_page_reloads_from_swap_files() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::new(swap_dir.clone(), DEFAULT_SWAP_RAM_BUDGET_BYTES);
    let slots: Vec<_> = (0..4)
        .map(|index| {
            let slot = store
                .insert(
                    &user_message(&format!("u-{index}"), "payload"),
                    SlotKind::Transcript,
                )
                .unwrap();
            store.set_slot_live(slot, true).unwrap();
            slot
        })
        .collect();
    store.seal_for_test();
    let page = store.slot_meta(slots[0]).unwrap().page;
    assert!(!store.page_is_hot(page), "封存后的段不应常驻映射");
    assert!(swap_files(store.swap_dir()) >= 1);
    for &slot in &slots {
        store.set_slot_live(slot, false).unwrap();
    }
    assert!(!store.page_is_hot(page));
    let loaded = store.load(slots[0]).unwrap();
    assert_eq!(loaded.head().id.0, "u-0");
    assert!(store.page_is_hot(page), "读取后进入 mmap 缓存");
    for &slot in &slots {
        store.set_slot_live(slot, true).unwrap();
    }
    store.set_slot_live(slots[0], false).unwrap();
    assert!(store.page_is_hot(page));
    store.set_slot_live(slots[1], false).unwrap();
    store.set_slot_live(slots[2], false).unwrap();
    store.set_slot_live(slots[3], false).unwrap();
    assert!(!store.page_is_hot(page), "最后一个 live 槽位离开后取消映射");
}

#[test]
fn swap_dir_failure_keeps_hot_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("not-a-dir");
    fs::write(&file_path, b"x").unwrap();
    let store = MessageStore::new(file_path, 0);
    let message = user_message("u-1", "still works");
    let slot = store.insert(&message, SlotKind::Transcript).unwrap();
    store.set_slot_live(slot, true).unwrap();
    assert_eq!(store.load(slot).unwrap().head().id.0, "u-1");
    store.set_slot_live(slot, false).unwrap();
    assert_eq!(store.load(slot).unwrap().head().id.0, "u-1");
}

#[test]
fn page_file_count_is_page_order_not_message_order() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir.clone(), 0, 2048);
    for index in 0..100 {
        let slot = store
            .insert(
                &user_message(&format!("u-{index}"), &"z".repeat(24)),
                SlotKind::Transcript,
            )
            .unwrap();
        store.set_slot_live(slot, true).unwrap();
    }
    store.seal_for_test();
    let pages = store.page_count();
    assert!(pages < store.slot_count());
    assert_eq!(swap_files(store.swap_dir()), pages);
}

#[test]
fn corrupt_page_returns_store_error() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir.clone(), 0, 1024);
    let slot = store
        .insert(&user_message("u-1", "corrupt me"), SlotKind::Transcript)
        .unwrap();
    store.seal_for_test();
    let page = store.slot_meta(slot).unwrap().page;
    let file = store.swap_dir().join(format!("{page:08x}.swap"));
    assert!(file.exists());
    fs::write(&file, b"").unwrap();
    assert!(store.load(slot).is_err());
}

#[test]
fn store_instances_are_isolated_and_cleaned_on_drop() {
    let (_dir, base) = temp_swap_dir();
    let first = MessageStore::with_page_size(base.clone(), 0, 128);
    let first_slot = first
        .insert(&user_message("a", &"x".repeat(100)), SlotKind::Transcript)
        .unwrap();
    first.set_slot_live(first_slot, true).unwrap();
    first.seal_for_test();
    let first_dir = first.swap_dir().clone();

    let second = MessageStore::with_page_size(base.clone(), 0, 128);
    let second_slot = second
        .insert(&user_message("b", &"y".repeat(100)), SlotKind::Transcript)
        .unwrap();
    second.set_slot_live(second_slot, true).unwrap();
    second.seal_for_test();
    let second_dir = second.swap_dir().clone();

    assert_ne!(first_dir, second_dir, "store 实例不能共享 swap 页目录");
    assert_eq!(first.load(first_slot).unwrap().head().id.0, "a");
    assert_eq!(second.load(second_slot).unwrap().head().id.0, "b");

    // 模拟会话关闭清理：只移除空基目录，不能误删活跃流仍持有的实例页文件。
    let _ = std::fs::remove_dir(&base);
    assert!(base.exists());
    assert_eq!(first.load(first_slot).unwrap().head().id.0, "a");

    drop(second);
    assert!(!second_dir.exists(), "最后一个 store 释放时清理实例目录");
    assert!(first_dir.exists(), "旧快照 store 的实例目录仍存活");
    assert_eq!(first.load(first_slot).unwrap().head().id.0, "a");

    drop(first);
    assert!(!first_dir.exists());
    assert!(!base.exists(), "会话基目录在最后一个实例释放后清理");
}

#[test]
fn oversized_message_gets_own_segment_and_reloads() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir, 0, 128);
    let first = store
        .insert(&user_message("small-1", "a"), SlotKind::Transcript)
        .unwrap();
    let big = store
        .insert(&user_message("big", &"x".repeat(600)), SlotKind::Transcript)
        .unwrap();
    let last = store
        .insert(&user_message("small-2", "b"), SlotKind::Transcript)
        .unwrap();
    store.seal_for_test();
    assert!(store.page_count() >= 3);
    assert_ne!(
        store.slot_meta(big).unwrap().page,
        store.slot_meta(first).unwrap().page
    );
    assert_eq!(store.load(first).unwrap().head().id.0, "small-1");
    assert_eq!(store.load(big).unwrap().head().id.0, "big");
    assert_eq!(store.load(last).unwrap().head().id.0, "small-2");
}

#[test]
fn mapping_cache_respects_budget() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir, 512, 256);
    let mut slots = Vec::new();
    for index in 0..16 {
        let slot = store
            .insert(
                &user_message(&format!("u-{index}"), &"w".repeat(40)),
                SlotKind::Transcript,
            )
            .unwrap();
        store.set_slot_live(slot, true).unwrap();
        slots.push(slot);
    }
    store.seal_for_test();
    assert!(store.page_count() >= 4);
    for &slot in &slots {
        assert_eq!(store.load(slot).unwrap().head().id.0, format!("u-{}", slot));
    }
    assert!(store.mapped_segment_bytes() <= 512);
    assert!(store.mapped_segment_count() <= 4);
}

#[test]
fn truncated_segment_returns_store_error() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir, 0, 1024);
    let slot = store
        .insert(&user_message("u-1", "truncated"), SlotKind::Transcript)
        .unwrap();
    store.seal_for_test();
    let page = store.slot_meta(slot).unwrap().page;
    let file = store.swap_dir().join(format!("{page:08x}.swap"));
    fs::write(&file, b"x").unwrap();
    assert!(store.load(slot).is_err());
}

#[test]
fn concurrent_insert_and_load_is_consistent() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = std::sync::Arc::new(MessageStore::with_page_size(swap_dir, 1024, 512));
    let mut handles = Vec::new();
    for worker in 0..4 {
        let store = std::sync::Arc::clone(&store);
        handles.push(std::thread::spawn(move || {
            let mut slots = Vec::new();
            for index in 0..40 {
                let id = format!("w{worker}-{index}");
                let slot = store
                    .insert(&user_message(&id, &"p".repeat(64)), SlotKind::Transcript)
                    .unwrap();
                store.set_slot_live(slot, true).unwrap();
                assert_eq!(store.load(slot).unwrap().head().id.0, id);
                slots.push((slot, id));
            }
            slots
        }));
    }
    let mut all = Vec::new();
    for handle in handles {
        all.extend(handle.join().unwrap());
    }
    assert_eq!(all.len(), 160);
    for (slot, id) in all {
        assert_eq!(store.load(slot).unwrap().head().id.0, id);
    }
}

#[test]
fn labelable_flags_match_message_id_injection_rules() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir, 0, 1024);
    let user = user_message("u-1", "hi");
    let assistant_text = assistant_message("a-1", "hello");
    let assistant_tool_only = message("a-2", Message::Assistant, Vec::new());
    let mut tool = message("t-1", Message::Tool, Vec::new());
    tool.head_mut().id = context_management_contracts::session::MessageId("".into());

    let user_slot = store.insert(&user, SlotKind::Transcript).unwrap();
    let text_slot = store.insert(&assistant_text, SlotKind::Transcript).unwrap();
    let plain_slot = store
        .insert(&assistant_tool_only, SlotKind::Transcript)
        .unwrap();
    let tool_slot = store.insert(&tool, SlotKind::Transcript).unwrap();
    let user_flags = store.slot_meta(user_slot).unwrap().flags;
    assert!(user_flags.is_user_message());
    assert!(!user_flags.assistant_has_text());
    let text_flags = store.slot_meta(text_slot).unwrap().flags;
    assert!(text_flags.is_assistant());
    assert!(text_flags.assistant_has_text());
    let plain_flags = store.slot_meta(plain_slot).unwrap().flags;
    assert!(plain_flags.is_assistant());
    assert!(!plain_flags.assistant_has_text());
    let tool_flags = store.slot_meta(tool_slot).unwrap().flags;
    assert!(tool_flags.empty_message_id());
    assert!(!tool_flags.is_user_message());
    assert!(!tool_flags.assistant_has_text());
}

#[test]
fn simple_text_codec_roundtrips_and_rejects_corrupt_bodies() {
    use super::page::{decode_message, encode_message};

    let original = user_message("u-codec", "hello 世界");
    let mut encoded = Vec::new();
    encode_message(&mut encoded, &original).unwrap();
    assert_eq!(encoded[0], 1, "simple user text should use compact tag");
    let decoded = decode_message(&encoded).unwrap();
    assert_eq!(format!("{decoded:?}"), format!("{original:?}"));
    assert!(decode_message(&[]).is_err());
    assert!(decode_message(&[2u8, 0]).is_err(), "unknown tag must fail");
    assert!(decode_message(&encoded[..encoded.len() - 1]).is_err());
    let mut trailing = encoded.clone();
    trailing.push(0);
    assert!(decode_message(&trailing).is_err());
}

#[test]
fn direct_simple_user_insert_matches_normal_insert() {
    let (_dir, swap_dir) = temp_swap_dir();
    let store = MessageStore::with_page_size(swap_dir, 0, 1024);
    let direct = store
        .insert_simple_user_text_bytes(b"u-direct", "", "", "hi")
        .unwrap();
    let normal = store
        .insert(&user_message("u-direct", "hi"), SlotKind::Transcript)
        .unwrap();
    let a = store.slot_meta(direct).unwrap();
    let b = store.slot_meta(normal).unwrap();
    assert_eq!(a.flags, b.flags);
    assert_eq!(a.message_id_hash, b.message_id_hash);
    assert_eq!(
        format!("{:?}", store.load(direct).unwrap()),
        format!("{:?}", store.load(normal).unwrap())
    );
}
