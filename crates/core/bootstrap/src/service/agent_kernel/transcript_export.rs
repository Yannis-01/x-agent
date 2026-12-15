//! Projects committed execution facts into the CodeAgent conversation.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use agent_runtime_contracts::agent_kernel::{PublishScan, RunStore};
use codeagent_plugin_agent_kernel::{CommittedFactProjection, SqliteRunStore, digest};
use context_management_contracts::session::{
    ConfirmedMessageError, ConversationMessage, Message, MessageBlock, MessageHead, MessageId,
    MessageWriteError, service::SessionService,
};
use core_contracts::agent_kernel::{
    CommitSeq, DurableFact, FactEnvelope, KernelError, KernelErrorCode, ModelBlock, ToolOutcome,
};
use core_contracts::{SessionId, ToolCallId, TurnId};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

const PAGE_SIZE: u32 = 64;
const SOURCE_DOMAIN: &str = "agent_kernel.host.transcript_source.v1";

pub(super) struct TranscriptExporter {
    store: Arc<SqliteRunStore>,
    sessions: Arc<SessionService>,
}

impl TranscriptExporter {
    pub(super) fn new(store: Arc<SqliteRunStore>, sessions: Arc<SessionService>) -> Self {
        Self { store, sessions }
    }

    async fn through(&self, turn_id: &TurnId, through: CommitSeq) -> Result<(), KernelError> {
        let mut checkpoint = self.store.transcript_export_checkpoint(turn_id)?;
        while checkpoint.0 < through.0 {
            let page = self
                .store
                .scan_publishable(PublishScan {
                    turn_id: turn_id.clone(),
                    after: Some(checkpoint),
                    limit: PAGE_SIZE,
                })
                .await?;
            if page.facts.is_empty() {
                return Err(KernelError::new(
                    KernelErrorCode::NotReady,
                    "export source is unavailable",
                ));
            }

            for fact in page.facts {
                if fact.commit_seq.0 > through.0 {
                    return Ok(());
                }
                if let Some((source, message)) = project(&fact)? {
                    if let Some(input) =
                        self.store.transcript_export_input(turn_id, &fact.run_id)?
                    {
                        input.validate()?;
                        let session = SessionId::new(input.conversation_id.as_str());
                        self.append(&session, &fact, source, message).await?;
                    }
                }
                self.store
                    .checkpoint_transcript_fact(turn_id, fact.commit_seq)?;
                checkpoint = fact.commit_seq;
            }
        }
        Ok(())
    }

    async fn append(
        &self,
        session: &SessionId,
        fact: &FactEnvelope,
        source: String,
        message: Message,
    ) -> Result<(), KernelError> {
        let request_digest = digest::domain_digest(
            "agent_kernel.host.transcript_fact.v1",
            digest::CANDIDATE_SCHEMA_VERSION,
            &json!({
                "conversation_id": session,
                "source": source,
                "fact": fact.payload_digest,
            }),
        )?
        .value;
        let append = || {
            self.sessions.api.append_confirmed_message(
                session,
                message.clone(),
                source.clone(),
                request_digest.clone(),
            )
        };
        let mut result = append().await;
        if matches!(
            result,
            Err(ConfirmedMessageError::Write(
                MessageWriteError::SessionNotFound
            ))
        ) {
            self.sessions
                .api
                .open_session(session, None, None)
                .await
                .map_err(|_| {
                    KernelError::new(
                        KernelErrorCode::NotReady,
                        "unable to restore transcript for export",
                    )
                })?;
            result = append().await;
        }
        result.map(|_| ()).map_err(|error| {
            let code = match error {
                ConfirmedMessageError::OperationConflict => KernelErrorCode::IdempotencyConflict,
                ConfirmedMessageError::InvalidInput => KernelErrorCode::InvalidInput,
                ConfirmedMessageError::NotReady | ConfirmedMessageError::Write(_) => {
                    KernelErrorCode::NotReady
                }
            };
            KernelError::new(code, "unable to confirm the transcript fact")
        })
    }

    async fn sweep(&self) -> Result<(), KernelError> {
        let mut after = None;
        loop {
            let turns = self
                .store
                .pending_transcript_exports(after.as_ref(), PAGE_SIZE)?;
            if turns.is_empty() {
                return Ok(());
            }
            for (turn_id, through) in turns {
                // A missing conversation does not block unrelated Turns.
                if let Err(error) = self.through(&turn_id, through).await {
                    tracing::debug!(code = ?error.code, "Committed transcript export will be retried");
                }
                after = Some(turn_id);
            }
        }
    }
}

impl CommittedFactProjection for TranscriptExporter {
    fn before_publish<'a>(
        &'a self,
        turn_id: &'a TurnId,
        seq: CommitSeq,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(self.through(turn_id, seq))
    }

    fn recover(self: Arc<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            loop {
                if let Err(error) = self.sweep().await {
                    tracing::debug!(code = ?error.code, "Transcript export sweep will be retried");
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        })
    }
}

/// Partition-scoped fact IDs must be combined with the Turn to form a message
/// identity unique throughout a conversation, including across restart.
fn project(fact: &FactEnvelope) -> Result<Option<(String, Message)>, KernelError> {
    let (assistant, content, model_response_id) = match &fact.fact {
        DurableFact::ModelResponseCommitted {
            model_request_id,
            content,
            tool_calls,
            ..
        } => {
            let mut blocks: Vec<_> = content
                .iter()
                .map(|block| match block {
                    ModelBlock::Text(text) => MessageBlock::Text { text: text.clone() },
                    ModelBlock::Reasoning(thinking) => MessageBlock::Thinking {
                        thinking: thinking.clone(),
                    },
                    ModelBlock::Content(content) => host_block(content),
                })
                .collect();
            blocks.extend(tool_calls.iter().map(|call| MessageBlock::ToolUse {
                id: ToolCallId::new(call.call_id.as_str()),
                name: call.tool_name.clone(),
                input: call.arguments.clone(),
            }));
            (true, blocks, Some(model_request_id.clone()))
        }
        DurableFact::ToolOutcomeCommitted {
            call_id, outcome, ..
        } => {
            let (content, is_error) = match outcome {
                ToolOutcome::Succeeded(result) => (result.content.clone(), false),
                _ => (
                    serde_json::to_value(outcome).map_err(|_| {
                        KernelError::new(
                            KernelErrorCode::Internal,
                            "unable to encode transcript outcome",
                        )
                    })?,
                    true,
                ),
            };
            (
                false,
                vec![MessageBlock::ToolResult {
                    tool_use_id: ToolCallId::new(call_id.as_str()),
                    content,
                    is_error,
                }],
                None,
            )
        }
        _ => return Ok(None),
    };
    let identity = digest::domain_digest(
        SOURCE_DOMAIN,
        digest::CANDIDATE_SCHEMA_VERSION,
        &json!({ "turn_id": fact.turn_id, "fact_id": fact.fact_id }),
    )?;
    let source = format!("kernel-fact-{}", identity.value);
    let meta = BTreeMap::from([
        (
            "source_fact_id".to_owned(),
            Value::String(fact.fact_id.as_str().to_owned()),
        ),
        (
            "source_turn_id".to_owned(),
            Value::String(fact.turn_id.as_str().to_owned()),
        ),
    ]);
    let message = ConversationMessage {
        head: MessageHead {
            id: MessageId(source.clone()),
            uuid: String::new(),
            timestamp: fact.occurred_at.0.clone(),
            is_persist: true,
            is_mute: true,
            meta,
        },
        subtype: None,
        content,
        model_response_id,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    };
    Ok(Some((
        source,
        if assistant {
            Message::Assistant(message)
        } else {
            Message::Tool(message)
        },
    )))
}

fn host_block(content: &core_contracts::agent_kernel::ModelContent) -> MessageBlock {
    let object = content.payload.as_object();
    match (content.kind.as_str(), object) {
        ("image", Some(object)) => MessageBlock::Image {
            value: object
                .get("source")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        },
        ("document", Some(object)) => MessageBlock::Document {
            value: object
                .get("payload")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        },
        ("tool_use", Some(object)) => MessageBlock::ToolUse {
            id: ToolCallId::new(
                object
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            ),
            name: object
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned(),
            input: object
                .get("input")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        },
        ("tool_result", Some(object)) => MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new(
                object
                    .get("tool_use_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            ),
            content: object
                .get("content")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            is_error: object
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        _ => MessageBlock::Text {
            text: content.text.clone().unwrap_or_default(),
        },
    }
}
