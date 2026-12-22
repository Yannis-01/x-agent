use super::*;

use cac_llm_contracts::{
    ModelReplyView, ModelRequestFinishedArgs, ModelRequestFinishedEvent,
    ModelRequestFinishedOutput, ModelRequestView,
};
use model_access_contracts::inference::{AdapterCall, CallMetadata, CallPurpose, StopReason};
use rusqlite::Connection;

/// 挂载真实 `ContextPlugin`，把 `usage.db` 指向测试临时目录。
async fn mounted_with_usage_db(dir: &std::path::Path) -> (Runtime, Context) {
    let (runtime, root) = support::runtime();
    root.plugin(
        support::FakeSessionPlugin,
        Arc::new(support::FakeSession::new()),
    )
    .await
    .unwrap();
    root.plugin(FakePromptPlugin, FakePrompt::new("SYS"))
        .await
        .unwrap();
    root.plugin(ContextPlugin, ContextPluginConfig::new(dir))
        .await
        .unwrap();
    (runtime, root)
}

fn request_view() -> ModelRequestView {
    ModelRequestView {
        method: "POST".into(),
        path: "/v1/chat/completions".into(),
        query: None,
        headers: Vec::new(),
        body: Vec::new(),
        streaming: true,
    }
}

fn call(metadata: CallMetadata) -> AdapterCall {
    AdapterCall {
        messages: Vec::new(),
        system: Vec::new(),
        tools: Vec::new(),
        metadata,
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    }
}

fn reply(usage: core_contracts::ModelUsage, message_id: Option<&str>) -> ModelReplyView {
    ModelReplyView {
        message_id: message_id.map(str::to_owned),
        content: Vec::new(),
        usage,
        finish: StopReason::EndTurn,
    }
}

fn finished_args(
    use_identity: bool,
    provider_id: Option<&str>,
    message_id: Option<&str>,
) -> ModelRequestFinishedArgs {
    let mut metadata = CallMetadata::default();
    metadata.session_id = use_identity.then(|| "session-usage".to_owned());
    metadata.agent_id = use_identity.then(|| "agent-usage".to_owned());
    ModelRequestFinishedArgs {
        model: ModelRef {
            provider_id: provider_id.map(str::to_owned),
            model_id: "model-usage".into(),
        },
        purpose: CallPurpose::Primary,
        attempt: 1_u32,
        request: request_view(),
        call: use_identity.then(|| call(metadata)),
        reply: reply(
            core_contracts::ModelUsage {
                input_tokens: 11,
                output_tokens: 22,
                cached_input_tokens: 3,
                cost_micros: 0,
            },
            message_id,
        ),
        cancellation: CancellationToken::new(),
    }
}

async fn dispatch(root: &Context, args: ModelRequestFinishedArgs) -> ModelRequestFinishedOutput {
    root.waterfall::<ModelRequestFinishedEvent, _, _>(args, |args| async move {
        Ok::<_, CallbackError>(ModelRequestFinishedOutput {
            reply: Some(args.reply),
            ..Default::default()
        })
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn context_records_usage_on_model_request_finish() {
    let dir = tempfile::tempdir().unwrap();
    let (_runtime, root) = mounted_with_usage_db(dir.path()).await;
    let output = dispatch(
        &root,
        finished_args(true, Some("provider-usage"), Some("request-usage")),
    )
    .await;
    assert_eq!(
        output.reply.unwrap().message_id.as_deref(),
        Some("request-usage")
    );

    let connection = Connection::open(dir.path().join("usage.db")).unwrap();
    let stored: (
        Option<String>,
        Option<String>,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        String,
    ) = connection
        .query_row(
            "SELECT session_id, agent_id, provider, model,
                    input_token, output_token, cache_read, cache_create, request_id
             FROM usage",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(stored.0.as_deref(), Some("session-usage"));
    assert_eq!(stored.1.as_deref(), Some("agent-usage"));
    assert_eq!(stored.2, "provider-usage");
    assert_eq!(stored.3, "model-usage");
    assert_eq!(stored.4, 11);
    assert_eq!(stored.5, 22);
    assert_eq!(stored.6, 3);
    assert_eq!(stored.7, 0);
    assert_eq!(stored.8, "request-usage");
}

#[tokio::test]
async fn context_records_usage_without_optional_identity() {
    let dir = tempfile::tempdir().unwrap();
    let (_runtime, root) = mounted_with_usage_db(dir.path()).await;
    let output = dispatch(&root, finished_args(false, None, None)).await;
    assert!(output.reply.is_some());

    let connection = Connection::open(dir.path().join("usage.db")).unwrap();
    let stored: (Option<String>, Option<String>, String, String) = connection
        .query_row(
            "SELECT session_id, agent_id, provider, request_id FROM usage",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(stored.0, None);
    assert_eq!(stored.1, None);
    assert_eq!(stored.2, "");
    assert_eq!(stored.3, "");
}

#[tokio::test]
async fn context_usage_write_failure_does_not_block_model_request() {
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("blocked");
    std::fs::write(&blocked, "not a directory").unwrap();
    let (_runtime, root) = mounted_with_usage_db(&blocked).await;
    let output = dispatch(
        &root,
        finished_args(true, Some("provider-usage"), Some("request-usage")),
    )
    .await;
    assert!(output.reply.is_some());
}
