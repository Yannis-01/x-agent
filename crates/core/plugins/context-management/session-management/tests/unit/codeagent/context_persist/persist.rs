//! `context-persist` 单结果落盘处理链的单元测试：阈值与 Infinity 豁免、预处理四分支、
//! 预览替换块、hook 载荷解析、真实媒体落盘成功/失败、目录总量控制与批量预算执行。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use context_management_contracts::SessionId;
use context_management_contracts::ToolCallId as ToolUseId;
use context_management_contracts::context::context_persist::{
    PersistOrigin, PersistSkipReason, PersistSource, PersistenceOutcome,
};
use context_management_contracts::session::service::SessionMediaService;
use hook_management_contracts::ExecuteCodeAgentHookRequest;
use serde_json::{Value, json};

use super::*;
use crate::codeagent::context_persist::{
    BudgetCandidate, DEFAULT_MAX_RESULT_SIZE_CHARS, MessageGroup, Preview, list_tool_results,
    utf16_len,
};
use crate::codeagent::session_media::SessionMedia;

const SID: &str = "11111111-1111-4111-8111-111111111111";

fn tool_use_id(value: &str) -> ToolUseId {
    ToolUseId::new(value.to_owned())
}

fn session_dir(home: &Path) -> PathBuf {
    let directory = home.join("projects").join("project").join(SID);
    std::fs::create_dir_all(&directory).expect("session directory");
    directory
}

fn media_service(home: &Path) -> Arc<SessionMediaService> {
    Arc::new(SessionMediaService {
        api: Box::new(SessionMedia::new(home).expect("session media")),
    })
}

fn single_request(content: Value, declared_max: Option<usize>) -> ToolResultPersistRequest {
    ToolResultPersistRequest {
        session_id: SID.to_owned(),
        tool_use_id: tool_use_id("tool-1"),
        tool_name: "Bash".to_owned(),
        content,
        declared_max_result_size_chars: declared_max,
        source: PersistSource::SingleResult,
        origin: PersistOrigin::Orchestration,
    }
}

fn hook_request(input: Value, hook_name: &str) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: hook_name.to_owned(),
        cwd: PathBuf::from("."),
        session_id: SID.to_owned(),
        input,
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(5_u64),
        non_interactive: false,
    }
}

#[test]
fn threshold_is_the_smaller_of_declared_and_ten_thousand() {
    assert_eq!(get_persistence_threshold(Some(50_000_usize)), 10_000_usize);
    assert_eq!(get_persistence_threshold(Some(2_000_usize)), 2_000_usize);
    assert_eq!(get_persistence_threshold(Some(10_000_usize)), 10_000_usize);
    assert_eq!(get_persistence_threshold(None), usize::MAX);
}

#[test]
fn infinity_declaration_is_exempt_from_persistence() {
    assert!(is_persistence_exempt(None));
    assert!(!is_persistence_exempt(Some(DEFAULT_MAX_RESULT_SIZE_CHARS)));
    let prepared = preprocess_tool_result("Read", &Value::String("x".repeat(20_000)), None);
    assert_eq!(prepared, Preprocessed::Exempted);
}

#[test]
fn empty_content_is_replaced_with_no_output_message() {
    let prepared = preprocess_tool_result("Bash", &Value::String(String::new()), Some(50_000));
    assert_eq!(
        prepared,
        Preprocessed::EmptyReplaced {
            replacement: "(Bash completed with no output)".to_owned(),
        }
    );
    assert_eq!(no_output_message("Read"), "(Read completed with no output)");
}

#[test]
fn image_block_skips_persistence() {
    let content = json!([
        {"type": "text", "text": "see screenshot"},
        {"type": "image", "source": {"type": "base64", "data": "..."}}
    ]);
    assert_eq!(
        preprocess_tool_result("Bash", &content, Some(50_000)),
        Preprocessed::ImageBlock
    );
}

#[test]
fn non_text_block_is_not_persistable() {
    let content = json!([{"type": "document", "source": {}}]);
    match preprocess_tool_result("Bash", &content, Some(50_000)) {
        Preprocessed::NotPersistable(error) => {
            assert_eq!(error.failure_stage, "serialize");
            assert_eq!(error.errno, None);
        }
        other => panic!("expected serialize failure, got {other:?}"),
    }
}

#[test]
fn below_threshold_content_is_skipped() {
    let content = Value::String("x".repeat(100_usize));
    assert_eq!(
        preprocess_tool_result("Bash", &content, Some(50_000)),
        Preprocessed::BelowThreshold
    );
}

#[test]
fn large_text_is_persistable_and_json_content_is_flagged() {
    let text = "x".repeat(12_000_usize);
    assert_eq!(
        preprocess_tool_result("Bash", &Value::String(text.clone()), Some(50_000)),
        Preprocessed::Persistable {
            text,
            is_json: false,
        }
    );
    let json_content = json!({"stdout": "y".repeat(12_000_usize)});
    match preprocess_tool_result("Bash", &json_content, Some(50_000)) {
        Preprocessed::Persistable { is_json, text } => {
            assert!(is_json);
            assert!(text.contains("\"stdout\""));
        }
        other => panic!("expected JSON persistable, got {other:?}"),
    }
}

#[test]
fn text_blocks_are_joined_and_counted_together() {
    let block_a = "a".repeat(6_000_usize);
    let block_b = "b".repeat(6_000_usize);
    let content = json!([
        {"type": "text", "text": block_a},
        {"type": "text", "text": block_b}
    ]);
    match preprocess_tool_result("Bash", &content, Some(50_000)) {
        Preprocessed::Persistable { text, is_json } => {
            assert!(!is_json);
            assert_eq!(utf16_len(&text), 12_001_usize);
            assert!(text.starts_with('a'));
            assert!(text.ends_with('b'));
        }
        other => panic!("expected joined text, got {other:?}"),
    }
}

#[test]
fn persisted_output_block_carries_path_size_and_preview() {
    let preview = Preview {
        preview: "first lines".to_owned(),
        has_more: true,
    };
    let block = build_persisted_output("//sid/plain/id", 12_345_usize, &preview);
    assert!(block.starts_with(PERSISTED_OUTPUT_PREFIX));
    assert!(block.contains("//sid/plain/id"));
    assert!(block.contains("12345 characters"));
    assert!(block.contains("first lines"));
    assert!(block.ends_with("</persisted-output>"));
}

#[test]
fn hook_request_maps_into_a_persist_request() {
    let request = hook_request(
        json!({
            "tool_name": "Bash",
            "tool_use_id": "tool-1",
            "tool_response": "output",
        }),
        "PostToolUse",
    );
    let parsed = ToolResultPersistRequest::from_hook_request(&request)
        .expect("parse hook payload")
        .expect("payload present");
    assert_eq!(parsed.session_id, SID);
    assert_eq!(parsed.tool_use_id, tool_use_id("tool-1"));
    assert_eq!(parsed.tool_name, "Bash");
    // 载荷没带声明值时按协议缺省。
    assert_eq!(
        parsed.declared_max_result_size_chars,
        Some(DEFAULT_MAX_RESULT_SIZE_CHARS)
    );
    assert_eq!(parsed.source, PersistSource::SingleResult);
    assert_eq!(parsed.origin, PersistOrigin::Orchestration);
}

#[test]
fn hook_request_reads_explicit_declarations() {
    let null_declaration = hook_request(
        json!({
            "tool_name": "Read",
            "tool_use_id": "tool-2",
            "tool_response": "output",
            "declared_max_result_size_chars": null,
        }),
        "PostToolUse",
    );
    let parsed = ToolResultPersistRequest::from_hook_request(&null_declaration)
        .expect("parse")
        .expect("payload present");
    assert_eq!(parsed.declared_max_result_size_chars, None);

    let numeric = hook_request(
        json!({
            "tool_name": "Read",
            "tool_use_id": "tool-3",
            "tool_response": "output",
            "declared_max_result_size_chars": 2_000,
        }),
        "PostToolUse",
    );
    let parsed = ToolResultPersistRequest::from_hook_request(&numeric)
        .expect("parse")
        .expect("payload present");
    assert_eq!(parsed.declared_max_result_size_chars, Some(2_000_usize));
}

#[test]
fn hook_request_without_required_fields_is_rejected_or_ignored() {
    let missing_name = hook_request(
        json!({"tool_use_id": "tool-1", "tool_response": "output"}),
        "PostToolUse",
    );
    assert_eq!(
        ToolResultPersistRequest::from_hook_request(&missing_name),
        Err(HookPayloadError::MissingToolName)
    );

    let missing_id = hook_request(
        json!({"tool_name": "Bash", "tool_response": "output"}),
        "PostToolUse",
    );
    assert_eq!(
        ToolResultPersistRequest::from_hook_request(&missing_id),
        Err(HookPayloadError::MissingToolUseId)
    );

    let other_event = hook_request(
        json!({"tool_name": "Bash", "tool_use_id": "tool-1"}),
        "PreToolUse",
    );
    assert_eq!(
        ToolResultPersistRequest::from_hook_request(&other_event),
        Ok(None)
    );

    let no_response = hook_request(
        json!({"tool_name": "Bash", "tool_use_id": "tool-1"}),
        "PostToolUse",
    );
    assert_eq!(
        ToolResultPersistRequest::from_hook_request(&no_response),
        Ok(None)
    );
}

#[tokio::test]
async fn persists_large_result_as_preview_and_updates_state() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = media_service(home.path());
    let persist = ContextPersist::new(Some(Arc::clone(&media)));
    let text = "x".repeat(12_000_usize);
    let outcome = persist
        .on_tool_result(single_request(
            Value::String(text),
            Some(DEFAULT_MAX_RESULT_SIZE_CHARS),
        ))
        .await;
    let PersistenceOutcome::Persisted(persisted) = outcome else {
        panic!("expected persisted outcome, got {outcome:?}");
    };
    assert_eq!(persisted.original_size, 12_000_usize);
    assert!(persisted.has_more);
    assert_eq!(utf16_len(&persisted.preview), 2_000_usize);
    assert!(!persisted.is_json);
    assert!(persisted.filepath.starts_with("session-media://"));

    let state = persist.snapshot_state(SID);
    let replacement = state
        .must_reapply(&tool_use_id("tool-1"))
        .expect("replacement recorded");
    assert!(replacement.starts_with(PERSISTED_OUTPUT_PREFIX));
    assert!(replacement.contains(&persisted.filepath));

    let stored = list_tool_results(&media).await.expect("list tool results");
    assert_eq!(stored.len(), 1_usize);
    assert_eq!(
        stored[0].size_bytes,
        u64::try_from(12_000_usize).unwrap(),
        "persisted bytes should match the original text"
    );
}

#[tokio::test]
async fn small_result_is_not_persisted() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = media_service(home.path());
    let persist = ContextPersist::new(Some(Arc::clone(&media)));
    let outcome = persist
        .on_tool_result(single_request(
            Value::String("short output".to_owned()),
            Some(DEFAULT_MAX_RESULT_SIZE_CHARS),
        ))
        .await;
    assert_eq!(
        outcome,
        PersistenceOutcome::Skipped {
            reason: PersistSkipReason::BelowThreshold
        }
    );
    assert!(list_tool_results(&media).await.expect("list").is_empty());
    assert!(persist.snapshot_state(SID).seen_ids.is_empty());
}

#[test]
fn forget_session_drops_replacement_state() {
    let persist = ContextPersist::new(None);
    persist.with_state(SID, |state| {
        state.freeze(tool_use_id("tool-1"));
    });
    assert!(!persist.snapshot_state(SID).seen_ids.is_empty());

    persist.forget_session(SID);

    assert!(
        persist.snapshot_state(SID).seen_ids.is_empty(),
        "关闭或删除后该会话状态应回到新会话默认值"
    );
}

#[tokio::test]
async fn image_block_and_exempt_results_are_skipped() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let persist = ContextPersist::new(Some(media_service(home.path())));
    let image = json!([{"type": "image", "source": {}}]);
    assert_eq!(
        persist
            .on_tool_result(single_request(image, Some(DEFAULT_MAX_RESULT_SIZE_CHARS)))
            .await,
        PersistenceOutcome::Skipped {
            reason: PersistSkipReason::ImageBlock
        }
    );
    let exempt = persist
        .on_tool_result(single_request(
            Value::String("x".repeat(20_000_usize)),
            None,
        ))
        .await;
    assert_eq!(
        exempt,
        PersistenceOutcome::Skipped {
            reason: PersistSkipReason::Exempted
        }
    );
}

#[tokio::test]
async fn non_text_block_returns_serialize_failure() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let persist = ContextPersist::new(Some(media_service(home.path())));
    let outcome = persist
        .on_tool_result(single_request(
            json!([{"type": "document", "source": {}}]),
            Some(DEFAULT_MAX_RESULT_SIZE_CHARS),
        ))
        .await;
    match outcome {
        PersistenceOutcome::Failed(error) => {
            assert_eq!(error.failure_stage, "serialize");
            assert_eq!(error.errno, None);
            assert!(error.retryable);
        }
        other => panic!("expected serialize failure, got {other:?}"),
    }
}

#[tokio::test]
async fn media_service_absence_degrades_to_failed() {
    let persist = ContextPersist::new(None);
    assert!(!persist.media_available());
    let outcome = persist
        .on_tool_result(single_request(
            Value::String("x".repeat(20_000_usize)),
            Some(DEFAULT_MAX_RESULT_SIZE_CHARS),
        ))
        .await;
    match outcome {
        PersistenceOutcome::Failed(error) => {
            assert_eq!(error.failure_stage, "write_file");
            assert_eq!(error.errno, None);
        }
        other => panic!("expected failed outcome, got {other:?}"),
    }
    // 没有媒体服务时容量控制直接跳过。
    assert_eq!(persist.enforce_total_size().await, Ok(None));
    assert!(
        !persist
            .register_capacity_control()
            .await
            .expect("media absent")
    );
}

#[tokio::test]
async fn total_size_control_reports_noop_below_cap() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = media_service(home.path());
    let persist = ContextPersist::new(Some(Arc::clone(&media)));
    persist
        .on_tool_result(single_request(
            Value::String("x".repeat(12_000_usize)),
            Some(DEFAULT_MAX_RESULT_SIZE_CHARS),
        ))
        .await;
    // 1 GiB 上限远未被单条结果触发。
    assert_eq!(persist.enforce_total_size().await, Ok(None));
}

#[tokio::test]
async fn message_budget_persists_largest_fresh_candidate() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = media_service(home.path());
    let persist = ContextPersist::new(Some(Arc::clone(&media)));
    let groups = vec![MessageGroup {
        message_ids: vec!["u1".to_owned()],
        candidates: vec![
            BudgetCandidate {
                tool_use_id: tool_use_id("big"),
                tool_name: "Bash".to_owned(),
                content: "x".repeat(60_000_usize),
            },
            BudgetCandidate {
                tool_use_id: tool_use_id("small"),
                tool_name: "Read".to_owned(),
                content: "y".repeat(10_000_usize),
            },
        ],
    }];
    let stats = persist
        .enforce_budget_groups(
            "persist-test",
            SID,
            &groups,
            50_000_usize,
            PersistOrigin::Orchestration,
        )
        .await;
    assert_eq!(stats.messages_over_budget, 1_usize);
    assert_eq!(stats.persist_failed_count, 0_usize);
    assert!(stats.chars_after < stats.chars_before);
    let stored = list_tool_results(&media).await.expect("list");
    assert_eq!(stored.len(), 1_usize);
    // 只有最大的 fresh 落盘，较小的 fresh 保留原样。
    assert!(
        persist
            .snapshot_state(SID)
            .must_reapply(&tool_use_id("big"))
            .is_some()
    );
    assert!(
        persist
            .snapshot_state(SID)
            .must_reapply(&tool_use_id("small"))
            .is_none()
    );
}

#[tokio::test]
async fn message_budget_replays_existing_replacement_without_io() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = media_service(home.path());
    let persist = ContextPersist::new(Some(Arc::clone(&media)));
    let groups = vec![MessageGroup {
        message_ids: vec!["u1".to_owned()],
        candidates: vec![BudgetCandidate {
            tool_use_id: tool_use_id("big"),
            tool_name: "Bash".to_owned(),
            content: "x".repeat(60_000_usize),
        }],
    }];
    let first = persist
        .enforce_budget_groups(
            "persist-test-1",
            SID,
            &groups,
            50_000_usize,
            PersistOrigin::Orchestration,
        )
        .await;
    assert_eq!(first.persist_failed_count, 0_usize);
    assert_eq!(
        list_tool_results(&media).await.expect("list").len(),
        1_usize
    );

    // 同一输入再跑一次：候选已是 mustReapply，零 I/O 重放，不再落新文件。
    let second = persist
        .enforce_budget_groups(
            "persist-test-2",
            SID,
            &groups,
            50_000_usize,
            PersistOrigin::Orchestration,
        )
        .await;
    assert_eq!(second.reapplied_count, 1_usize);
    assert_eq!(
        list_tool_results(&media).await.expect("list").len(),
        1_usize
    );
}

#[tokio::test]
async fn capacity_control_registration_is_reported() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let persist = ContextPersist::new(Some(media_service(home.path())));
    assert!(persist.media_available());
    assert!(persist.register_capacity_control().await.expect("register"));
}

#[test]
fn session_id_is_used_as_media_scope() {
    // 保护性断言：会话 ID 必须是媒体服务要求的 UUID 形状，否则 to_media 会拒绝。
    let session = SessionId::new(SID);
    context_management_contracts::validate_session_id(&session).expect("uuid-shaped session id");
}
