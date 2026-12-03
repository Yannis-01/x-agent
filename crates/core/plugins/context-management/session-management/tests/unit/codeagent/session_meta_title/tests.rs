//! `session-meta-title` 的规则单元测试：占位标题过滤、显示优先级、AI 覆盖门控与
//! `session.meta.change.pre` 决策。
//!
//! 元数据端口用 `support::meta_service` 的假件（不经过 Cordis waterfall），因此门控直接调用
//! `guard_change_pre` 验证；waterfall 的真实装配由 `tests/plugin/` 覆盖。

use std::sync::Arc;

use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::service::session::SessionMetaService;
use context_management_contracts::session_management::session::session_meta::{
    DeleteSessionMetaParams, MetaChangeDecision, MetaChangePayload, MetaChangeSource, MetaError,
    MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi, SetSessionMetaParams,
};
use context_management_contracts::session_management::session::session_meta_title::TitleSource;
use core_contracts::SessionId;
use serde_json::{Value, json};

use super::*;
use crate::support::{FakeLifecycle, FakeMetaApi, meta_service};

fn sid(name: &str) -> SessionId {
    SessionId::from(name)
}

/// 构造一条 `session.meta.change.pre` 载荷（写入方默认为本插件）。
fn change(name: &str, value: Value, source: MetaChangeSource) -> MetaChangePayload {
    MetaChangePayload {
        session_id: sid("s"),
        name: name.to_owned(),
        plugin_name: PLUGIN_NAME.to_owned(),
        old_value: None,
        value,
        source,
    }
}

fn harness() -> (SessionMetaTitle, FakeMetaApi) {
    let (meta, fake) = meta_service();
    (SessionMetaTitle::new(meta), fake)
}

/// 读回当前会话在本插件键下的字段值。
async fn stored(fake: &FakeMetaApi, name: &str) -> Option<Value> {
    fake.get_session_meta(&sid("s"), PLUGIN_NAME, name)
        .await
        .unwrap()
}

#[tokio::test]
async fn placeholder_titles_are_not_persisted() {
    let (title, fake) = harness();
    let session = sid("s");
    for placeholder in [
        "TUI session: abc",
        "TUI:xyz",
        "opentui: 1",
        "New session",
        "untitled: 7",
        "",
        "   ",
    ] {
        title
            .save_custom_title(&session, placeholder, TitleSource::User, None)
            .await
            .unwrap();
        assert_eq!(
            stored(&fake, CUSTOM_TITLE).await,
            None,
            "占位标题不得落盘：{placeholder:?}"
        );
    }
}

#[tokio::test]
async fn custom_title_is_trimmed_and_persisted_under_the_plugin_name() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_custom_title(&session, "  Fix login  ", TitleSource::User, None)
        .await
        .unwrap();
    assert_eq!(stored(&fake, CUSTOM_TITLE).await, Some(json!("Fix login")));
    assert_eq!(
        title.title(&session).await.unwrap(),
        Some("Fix login".into())
    );
}

#[tokio::test]
async fn display_chain_prefers_custom_then_ai_then_first_prompt() {
    let (title, fake) = harness();
    // custom_title 优先。
    let named = sid("named");
    fake.insert_with_plugin(&named, PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    fake.insert_with_plugin(&named, PLUGIN_NAME, AI_TITLE, json!("generated"));
    fake.insert_with_plugin(&named, PLUGIN_NAME, FIRST_PROMPT, json!("first prompt"));
    assert_eq!(
        title.title(&named).await.unwrap(),
        Some("user title".into())
    );

    // 占位 custom_title 降级到 ai_title。
    let generated = sid("generated");
    fake.insert_with_plugin(&generated, PLUGIN_NAME, CUSTOM_TITLE, json!("New session"));
    fake.insert_with_plugin(&generated, PLUGIN_NAME, AI_TITLE, json!("generated"));
    fake.insert_with_plugin(&generated, PLUGIN_NAME, FIRST_PROMPT, json!("first prompt"));
    assert_eq!(
        title.title(&generated).await.unwrap(),
        Some("generated".into())
    );

    // 没有有效 custom/ai 时回退首条提示。
    let prompt = sid("prompt");
    fake.insert_with_plugin(&prompt, PLUGIN_NAME, FIRST_PROMPT, json!("first prompt"));
    assert_eq!(
        title.title(&prompt).await.unwrap(),
        Some("first prompt".into())
    );

    // 全空时返回 None，由调用方回退到 `(session)`。
    assert_eq!(title.title(&sid("empty")).await.unwrap(), None);
}

#[test]
fn display_order_is_data_not_control_flow() {
    // AR-ST-06：显示链的顺序本身就是数据，扩展字段只需加表项。
    assert_eq!(
        TitleField::DISPLAY_ORDER,
        [TitleField::Custom, TitleField::Ai, TitleField::FirstPrompt]
    );
    assert_eq!(TitleField::Custom.name(), CUSTOM_TITLE);
    assert_eq!(TitleField::Ai.name(), AI_TITLE);
    assert_eq!(TitleField::FirstPrompt.name(), FIRST_PROMPT);
}

#[tokio::test]
async fn pre_write_gates_block_on_a_user_title() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    assert!(
        title
            .gate_blocks(&sid("s"), GenerationGate::CustomTitlePresent)
            .await
            .unwrap()
    );
    assert!(
        !title
            .gate_blocks(&sid("s"), GenerationGate::AiTitlePresent)
            .await
            .unwrap()
    );
    assert!(
        title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn pre_write_gates_block_on_an_existing_ai_title() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, AI_TITLE, json!("generated"));
    assert!(
        title
            .gate_blocks(&sid("s"), GenerationGate::AiTitlePresent)
            .await
            .unwrap()
    );
    assert!(
        title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn pre_write_gates_pass_for_an_unnamed_session() {
    let (title, _) = harness();
    assert!(
        !title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn placeholder_custom_title_does_not_block_generation() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("TUI:"));
    assert!(
        !title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn auto_title_is_rejected_when_the_user_already_named() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_custom_title(&session, "user title", TitleSource::User, None)
        .await
        .unwrap();
    let error = title
        .save_custom_title(&session, "auto title", TitleSource::Auto, None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, MetaError::Rejected { name, .. } if name == CUSTOM_TITLE),
        "用户命名必须阻止系统自动命名"
    );
    assert_eq!(stored(&fake, CUSTOM_TITLE).await, Some(json!("user title")));
}

#[tokio::test]
async fn auto_title_replaces_a_placeholder_custom_title() {
    let (title, fake) = harness();
    let session = sid("s");
    fake.insert_with_plugin(&session, PLUGIN_NAME, CUSTOM_TITLE, json!("TUI:"));
    title
        .save_custom_title(&session, "auto title", TitleSource::Auto, None)
        .await
        .unwrap();
    assert_eq!(stored(&fake, CUSTOM_TITLE).await, Some(json!("auto title")));
}

#[tokio::test]
async fn ai_title_is_skipped_when_the_user_named_the_session() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_custom_title(&session, "user title", TitleSource::User, None)
        .await
        .unwrap();
    assert!(!title.save_ai_title(&session, "generated").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, None);
    assert_eq!(
        title.title(&session).await.unwrap(),
        Some("user title".into())
    );
}

#[tokio::test]
async fn ai_title_is_persisted_once_and_kept_when_generation_runs_again() {
    let (title, fake) = harness();
    let session = sid("s");
    assert!(title.save_ai_title(&session, "generated").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("generated")));
    assert!(!title.save_ai_title(&session, "regenerated").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("generated")));
}

#[tokio::test]
async fn blank_ai_candidates_are_not_persisted() {
    let (title, fake) = harness();
    assert!(!title.save_ai_title(&sid("s"), "   ").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn first_prompt_is_recorded_and_blank_input_is_ignored() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_first_prompt(&session, "  first prompt ")
        .await
        .unwrap();
    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("first prompt"))
    );
    title.save_first_prompt(&session, "   ").await.unwrap();
    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("first prompt"))
    );
}

#[tokio::test]
async fn change_pre_rejects_ai_title_overwriting_a_user_title() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    let decision = title
        .guard_change_pre(&change(AI_TITLE, json!("generated"), MetaChangeSource::Set))
        .await;
    assert!(matches!(decision, MetaChangeDecision::Reject { .. }));
}

/// 一组"不是覆盖式写 AI 标题"的载荷：写入方/字段/来源任一不符都应放行。
fn non_overwrite_cases() -> Vec<(&'static str, MetaChangePayload)> {
    let mut other_writer = change(AI_TITLE, json!("generated"), MetaChangeSource::Set);
    other_writer.plugin_name = "session-worktree".to_owned();
    vec![
        (
            "用户命名写入",
            change(CUSTOM_TITLE, json!("renamed"), MetaChangeSource::Set),
        ),
        (
            "删除 AI 标题",
            change(AI_TITLE, Value::Null, MetaChangeSource::Delete),
        ),
        (
            "首条提示写入",
            change(FIRST_PROMPT, json!("prompt"), MetaChangeSource::Set),
        ),
        ("其他写入方的同名键", other_writer),
    ]
}

#[tokio::test]
async fn change_pre_allows_non_overwrite_writes() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    for (case, payload) in non_overwrite_cases() {
        assert!(
            matches!(
                title.guard_change_pre(&payload).await,
                MetaChangeDecision::Allow
            ),
            "应放行：{case}"
        );
    }
}

#[tokio::test]
async fn change_pre_allows_ai_title_when_the_session_is_unnamed() {
    let (title, _) = harness();
    assert!(matches!(
        title
            .guard_change_pre(&change(AI_TITLE, json!("generated"), MetaChangeSource::Set))
            .await,
        MetaChangeDecision::Allow
    ));
}

/// 一个总是失败的 `session-meta` 门面：验证投影不可读时门控拒绝覆盖而不是放行。
struct BrokenMeta;

impl SessionMetaApi for BrokenMeta {
    fn set_session_meta<'a>(
        &'a self,
        _params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        unreachable!("门控不写元数据")
    }

    fn get_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        let name = name.to_owned();
        Box::pin(async move {
            Err(MetaError::Persist {
                name,
                reason: "projection unavailable".to_owned(),
            })
        })
    }

    fn get_session_metas<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        unreachable!("门控只读单个字段")
    }

    fn delete_session_meta_key<'a>(
        &'a self,
        _params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        unreachable!("门控不删元数据")
    }

    fn delete_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        unreachable!("门控不删元数据")
    }
}

#[tokio::test]
async fn change_pre_rejects_ai_title_when_the_projection_is_unreadable() {
    let title = SessionMetaTitle::new(Arc::new(SessionMetaService {
        api: Box::new(BrokenMeta),
        lifecycle: Box::new(FakeLifecycle::default()),
    }));
    let decision = title
        .guard_change_pre(&change(AI_TITLE, json!("generated"), MetaChangeSource::Set))
        .await;
    assert!(
        matches!(decision, MetaChangeDecision::Reject { .. }),
        "读不到用户命名时不能放行 AI 覆盖"
    );
}
