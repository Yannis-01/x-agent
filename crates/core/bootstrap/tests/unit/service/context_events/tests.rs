//! `session_info` 的字段组装：`session.updated` 带上本次变更的元数据，已知键另行映射到
//! core-wire 已有的顶层可选字段；`session.created` 不带变更。

use super::{SessionFacts, session_info};
use context_management_contracts::session::session_meta::MetaChangedEntry;
use context_management_contracts::transcript::transcript::MetadataEventSource;
use serde_json::{Value, json};

fn facts() -> SessionFacts {
    SessionFacts {
        directory: "/proj".into(),
        created_at: 1000.0,
        updated_at: 2000.0,
    }
}

fn changed(name: &str, value: Value) -> MetaChangedEntry {
    MetaChangedEntry {
        plugin_name: "test-plugin".into(),
        name: name.into(),
        value: Some(value),
        source: MetadataEventSource::Set,
        transcript_revision: 1,
        metadata_projection_revision: 1,
    }
}

fn deleted(name: &str) -> MetaChangedEntry {
    MetaChangedEntry {
        plugin_name: "test-plugin".into(),
        name: name.into(),
        value: None,
        source: MetadataEventSource::Delete,
        transcript_revision: 1,
        metadata_projection_revision: 1,
    }
}

#[test]
fn a_changed_key_is_carried_in_metadata() {
    let info = session_info("s1", &facts(), "t", &[changed("scratch", json!("x"))]);

    assert_eq!(info["metadata"]["scratch"], json!("x"));
}

#[test]
fn known_keys_are_mirrored_to_the_existing_top_level_fields() {
    let info = session_info(
        "s1",
        &facts(),
        "t",
        &[
            changed("custom_title", json!("Fix login")),
            changed("first_prompt", json!("帮我看下登录")),
            changed("tag", json!("archived")),
            changed("permission_mode", json!("plan")),
        ],
    );

    assert_eq!(info["customTitle"], json!("Fix login"));
    assert_eq!(info["firstPrompt"], json!("帮我看下登录"));
    assert_eq!(info["tag"], json!("archived"));
    // `core-wire` 的 `Session` 里这个字段没有 camelCase 别名，线上名就是 `permission_mode`。
    assert_eq!(info["permission_mode"], json!("plan"));
}

#[test]
fn a_key_without_a_top_level_field_is_only_carried_in_metadata() {
    // `ai_title` 没有对应的 core-wire 字段：只进 metadata，不为它新增契约字段。
    let info = session_info(
        "s1",
        &facts(),
        "t",
        &[changed("ai_title", json!("AI title"))],
    );

    assert_eq!(info["metadata"]["ai_title"], json!("AI title"));
    assert!(info.get("aiTitle").is_none());
}

#[test]
fn a_value_that_is_not_a_string_is_only_carried_in_metadata() {
    // 元数据值是无 schema 的 JSON；顶层字段是强类型字符串，形态不符时只进 metadata。
    let info = session_info(
        "s1",
        &facts(),
        "t",
        &[changed("permission_mode", json!({ "mode": "plan" }))],
    );

    assert_eq!(
        info["metadata"]["permission_mode"],
        json!({ "mode": "plan" })
    );
    assert!(info.get("permission_mode").is_none());
}

#[test]
fn an_unknown_permission_mode_is_only_carried_in_metadata() {
    let info = session_info(
        "s1",
        &facts(),
        "t",
        &[changed("permission_mode", json!("some-future-mode"))],
    );

    assert_eq!(
        info["metadata"]["permission_mode"],
        json!("some-future-mode")
    );
    assert!(info.get("permission_mode").is_none());
}

#[test]
fn a_deleted_key_is_not_carried() {
    let info = session_info("s1", &facts(), "t", &[deleted("tag")]);

    assert!(info.get("metadata").is_none());
    assert!(info.get("tag").is_none());
}

#[test]
fn no_changed_entries_produces_no_metadata() {
    // `session.created` 走这条路径：输出与增加元数据之前完全一致。
    let info = session_info("s1", &facts(), "t", &[]);

    assert!(info.get("metadata").is_none());
    assert_eq!(info["title"], json!("t"));
}

#[test]
fn the_slug_is_the_session_id_without_dashes_truncated_to_eight_characters() {
    // `slug` 在 `core-wire` 里必填，但会话没有单独的短名来源：用 ID 去掉 `-` 后的前 8 个字符。
    let info = session_info("3c1d3f2e-0a4b-4c5d-8e6f-0123456789ab", &facts(), "t", &[]);

    assert_eq!(info["slug"], json!("3c1d3f2e"));
}
