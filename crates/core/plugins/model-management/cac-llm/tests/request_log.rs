//! End-to-end checks using real session directories and plugin disposal.
use cac_llm_contracts::request_log::{AttemptEvent, RequestInfo, observe_attempt};
use cac_llm_contracts::services::RequestLog;
use codeagent_plugin_cac_llm::LlmRequestPlugin;
use codeagent_plugin_session_management::{
    codeagent::{
        session::config::SessionConfig, session_meta::SessionMetaConfig, transcript::Transcript,
        transcript_jsonl::JsonlStoreConfig,
    },
    plugin::codeagent::{
        session::SessionPlugin, session_meta::SessionMetaPlugin, transcript_jsonl::TranscriptJsonl,
    },
};
use context_management_contracts::session::{
    service::SessionService, session::CreateSessionParams,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::{CancellationToken, ErrorCategory, ModelUsage, SessionId};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallControls, CallPurpose, Chunk, MessageContent, Role,
};
use serde_json::{Value, json};
use std::io::Read;

const ID: &str = "11111111-1111-4111-8111-111111111111";

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Append,
    Retry,
    HeadersOnly,
    RetriedTimeout,
    Drop,
    Timeout,
    Disabled,
    Temporary,
    Deleted,
}

async fn records(scenario: Scenario) -> Vec<Value> {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let mut fibers = Vec::new();
    macro_rules! mount {
        ($plugin:expr,$config:expr) => {
            fibers.push(
                context
                    .spawn(PreparedPlugin::prepare($plugin, $config).unwrap())
                    .await
                    .unwrap(),
            )
        };
    }
    mount!(Transcript::new(), ());
    mount!(TranscriptJsonl, JsonlStoreConfig::new(dir));
    mount!(
        SessionMetaPlugin,
        SessionMetaConfig {
            db_path: Some(dir.join("meta.db")),
            ..Default::default()
        }
    );
    mount!(
        SessionPlugin::default(),
        SessionConfig {
            config_home: dir.to_owned(),
            ..SessionConfig::from_env()
        }
    );
    mount!(LlmRequestPlugin, scenario != Scenario::Disabled);
    let sessions = context.get::<SessionService>().unwrap();
    let cwd = dir.to_owned();
    let path = sessions
        .call_async(|s, _| async move {
            let id = SessionId::from(ID);
            s.api
                .create_session(CreateSessionParams {
                    session_id: Some(id.clone()),
                    disable_persistence: scenario == Scenario::Temporary,
                    cwd: Some(cwd),
                    ..Default::default()
                })
                .await
                .unwrap();
            s.api.get_session_data_dir(&id).unwrap()
        })
        .await
        .unwrap();
    assert!(path.starts_with(dir.join("projects")));
    let logger = context.get::<RequestLog>().unwrap();
    let mut call = AdapterCall {
        messages: vec![],
        system: vec![],
        tools: vec![],
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    };
    let mut controls = CallControls::default();
    controls.temperature = Some(0.3);
    for n in 0..if scenario == Scenario::Append { 4 } else { 1 } {
        call.messages.push(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(format!("msg{n}")),
        });
        let wrap = logger
            .call(|log, _| {
                log.for_call(RequestInfo {
                    session: &ID.into(),
                    request: "request",
                    source: if n == 3 { "compact" } else { "sdk" },
                    agent: (n == 2).then_some("child"),
                    model: "test-model",
                    call: &std::sync::Arc::new(call.clone()),
                    controls: &controls,
                })
            })
            .unwrap();
        if matches!(scenario, Scenario::Disabled | Scenario::Temporary) {
            assert!(wrap.is_none());
            assert!(!path.join("llm").exists());
            return Vec::new();
        }
        let wrap = wrap.unwrap();
        if scenario == Scenario::Deleted {
            // Hold an already admitted call across deletion, then start polling it.
            sessions
                .call_async(|s, _| async move {
                    s.api.delete_session(&ID.into()).await.unwrap();
                })
                .await
                .unwrap();
            assert!(!path.exists());
        }
        let stream = async_stream::stream! {
            observe_attempt(AttemptEvent::Start);
            if scenario == Scenario::HeadersOnly {
                observe_attempt(AttemptEvent::HttpStatus(503));
            }
            if scenario == Scenario::RetriedTimeout {
                observe_attempt(AttemptEvent::RetryTimeout);
                observe_attempt(AttemptEvent::Start);
            }
            if scenario == Scenario::Retry {
                observe_attempt(AttemptEvent::HttpError(429, Some(br#"{"error":{"message":"slow"}}"#)));
                observe_attempt(AttemptEvent::Start);
            }
            yield Chunk::TextDelta { block_index: 0, text: "partial".into() };
            yield Chunk::Usage(ModelUsage { output_tokens: 2, ..Default::default() });
            let category = match scenario {
                Scenario::Retry => ErrorCategory::Cancelled,
                Scenario::Timeout => ErrorCategory::Timeout,
                _ => ErrorCategory::Validation,
            };
            yield Chunk::Finish(Err(category.into()));
        };
        let mut output = wrap(Box::pin(stream));
        if matches!(scenario, Scenario::Drop | Scenario::HeadersOnly) {
            assert!(matches!(output.next().await, Some(Chunk::TextDelta { .. })));
            drop(output);
        } else {
            while output.next().await.is_some() {}
        }
    }
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
    if scenario == Scenario::Deleted {
        assert!(!path.exists());
        return Vec::new();
    }
    let bytes = std::fs::read(path.join("llm/requests.jsonl.gz")).unwrap();
    let mut reader = bytes.as_slice();
    let mut lines = vec![];
    while !reader.is_empty() {
        let mut line = String::new();
        flate2::bufread::GzDecoder::new(&mut reader)
            .read_to_string(&mut line)
            .unwrap();
        assert!(line.ends_with('\n'));
        assert_eq!(line.lines().count(), 1);
        lines.push(serde_json::from_str(&line).unwrap());
    }
    lines
}

/// SDV for session isolation, projection and replay of independent members.
#[tokio::test]
async fn sdv_session_records() {
    let rows = records(Scenario::Append).await;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["type"], "full");
    assert_eq!(rows[0]["params"]["temperature"], 0.3);
    assert_eq!(rows[0]["params"]["model"], "test-model");
    assert_eq!(rows[1]["type"], "diff");
    assert_eq!(
        rows[1]["delta"],
        json!([{"op":"add","path":"/messages/-","value":{"role":"user","content":"msg1"}}])
    );
    let mut replay = rows[0]["params"].clone();
    replay["messages"]
        .as_array_mut()
        .unwrap()
        .push(rows[1]["delta"][0]["value"].clone());
    assert_eq!(
        replay["messages"],
        json!([{"role":"user","content":"msg0"},{"role":"user","content":"msg1"}])
    );
    assert_eq!(rows[2]["type"], "full");
    assert_eq!(rows[2]["agentId"], "child");
    assert_eq!(rows[3]["type"], "full");
    assert_eq!(rows[3]["querySource"], "compact");
}

#[tokio::test]
async fn interrupted_error_body_preserves_status_once() {
    let rows = records(Scenario::HeadersOnly).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["type"], "error");
    assert_eq!(rows[1]["httpStatus"], 503);
    assert!(rows[1]["errorBody"].is_null());
}

#[tokio::test]
async fn retry_closes_previous_timeout_before_numbering_next_request() {
    let rows = records(Scenario::RetriedTimeout).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1]["reason"], "timeout");
    assert_eq!(rows[1]["attemptNumber"], 1);
    assert_eq!(rows[2]["attemptNumber"], 2);
}

/// SDV for a retry after an upstream failure and a partially consumed response.
#[tokio::test]
async fn sdv_attempts() {
    let rows = records(Scenario::Retry).await;
    assert_eq!(rows.len(), 4);
    for (row, attempt) in rows.iter().zip([1, 1, 2, 2]) {
        assert_eq!(row["requestId"], "request");
        assert_eq!(row["sessionId"], ID);
        assert_eq!(row["attemptNumber"], attempt);
        assert!(row["timestamp"].is_string());
    }
    assert_eq!(rows[1]["type"], "error");
    assert_eq!(rows[1]["httpStatus"], 429);
    assert_eq!(rows[1]["message"], "slow");
    assert_eq!(rows[1]["errorBody"]["error"]["message"], "slow");
    assert_eq!(rows[2]["type"], "diff");
    assert_eq!(rows[3]["type"], "abort");
    assert_eq!(rows[3]["reason"], "user");
    assert_eq!(rows[3]["partialContent"][0]["text"], "partial");
    assert_eq!(rows[3]["usage"]["output_tokens"], 2);
}

/// SDV for early termination without a Finish chunk and for timeouts.
#[tokio::test]
async fn sdv_early_termination() {
    for (scenario, reason) in [
        (Scenario::Drop, "stream_dropped"),
        (Scenario::Timeout, "timeout"),
    ] {
        let rows = records(scenario).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["reason"], reason);
        assert_eq!(
            rows[1]["partialContent"],
            json!([{"type":"text","text":"partial"}])
        );
    }
}

/// SDV for disabled recording and non-persistent sessions.
#[tokio::test]
async fn sdv_no_files_when_disabled() {
    for scenario in [Scenario::Disabled, Scenario::Temporary] {
        assert!(records(scenario).await.is_empty());
    }
}

#[tokio::test]
async fn late_stream_does_not_restore_deleted_session() {
    assert!(records(Scenario::Deleted).await.is_empty());
}
