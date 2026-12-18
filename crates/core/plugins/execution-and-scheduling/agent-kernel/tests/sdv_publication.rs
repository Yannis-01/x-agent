//! SDV: production EventSink durable publication (AK-AC-13 publication path).
//! Whitelist projection, journal-receipt-only Published, publish_key+digest
//! window dedup, same-key conflict and window expiry (contract_freeze.md 3.6/3.8).

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::EventSink;
use codeagent_plugin_agent_kernel::PUBLIC_EVENT_DOMAIN;
use codeagent_plugin_agent_kernel::digest::domain_digest;
use core_contracts::agent_kernel::KernelErrorCode;
use support::publication::*;

#[tokio::test]
async fn published_requires_a_journal_save_receipt() {
    let journal = temp_journal();
    let sink = sink(Arc::clone(&journal), real_clock());
    let before = journal.position();
    let event = durable_event("session.completed", "fact-1", 1);
    let receipt = sink.publish_durable(event.clone()).await.unwrap();
    assert_eq!(receipt.publish_key, event.publish_key);
    assert_eq!(receipt.payload_digest, event.payload_digest);
    // Published only when all three journal identities are present.
    assert!(receipt.journal_identity.is_some());
    assert!(receipt.journal_fact_id.is_some());
    assert!(receipt.cursor.is_some());
    assert_eq!(
        receipt.journal_identity.as_deref(),
        Some(journal.identity().as_str())
    );
    assert_eq!(journal.position(), before + 1);
    let cursor = receipt.cursor.as_deref().unwrap();
    let position = journal.resolve_cursor(&global_view(), cursor).unwrap();
    assert_eq!(position, before + 1);
}

#[tokio::test]
async fn assistant_text_follows_its_parent_binding_and_precedes_prompt_completion() {
    use agent_runtime_contracts::agent_kernel::{LoopFactory, StartRunRequest};
    use codeagent_plugin_agent_kernel::r#loop::{LoopHostContext, LoopHostContexts, run_id_for};
    use codeagent_plugin_agent_kernel::{
        AgentKernel, HostContextRegistry, KernelPorts, MemoryRunStore,
    };
    use core_contracts::{SessionId, TurnId, agent_kernel::OperationId};
    use support::mocks::{MockModelPort, MockPolicyService, MockToolPort, PolicyScript};

    let journal = temp_journal();
    let contexts = Arc::new(HostContextRegistry::default());
    let operation_id = OperationId::new("op-input");
    let turn_id = TurnId::new("turn-input");
    contexts.register(
        LoopHostContext {
            session_id: SessionId::from("session-a"),
            run_id: run_id_for(&operation_id),
            input_message_id: Some("user-message".into()),
            workspace: None,
            agent_context: Arc::default(),
        },
        turn_id.clone(),
    );
    let store = Arc::new(MemoryRunStore::new());
    let binding = support::binding();
    let mut ports = KernelPorts::required(
        Arc::new(MockModelPort::text("reply")),
        Arc::new(MockToolPort::new(
            vec![],
            binding.tool_catalog_digest.clone(),
        )),
        store.clone(),
        Arc::new(MockPolicyService::new(store, PolicyScript::Allow)),
    );
    ports.events = Some(Arc::new(
        sink(journal.clone(), real_clock()).with_contexts(Some(contexts)),
    ));
    let kernel = AgentKernel::new(ports);
    let handle = kernel
        .start(StartRunRequest {
            confirmed_input: None,
            schema_version: 1,
            operation_id,
            turn_id,
            input: "hello".into(),
            binding,
        })
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while journal.position() < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("missing reply or completion");
    let page = journal.read(&global_view(), 0, 10).unwrap();
    let events: Vec<_> = page
        .records
        .iter()
        .map(|r| r.public_event().unwrap())
        .collect();
    assert_eq!(
        events.iter().map(|e| e.r#type.as_str()).collect::<Vec<_>>(),
        [
            "message.updated",
            "message.part.updated",
            "session.completed"
        ]
    );
    assert!(
        events
            .iter()
            .all(|e| e.properties["sessionID"] == "session-a")
    );
    let info = &events[0].properties["info"];
    let part = &events[1].properties["part"];
    assert_eq!(info["role"], "assistant");
    assert_eq!(info["parentID"], "user-message");
    assert_eq!(info["sessionID"], "session-a");
    assert_eq!(part["sessionID"], "session-a");
    assert_eq!(part["messageID"], info["id"]);
    assert_eq!(part["text"], "reply");
    assert_eq!(events[2].properties["promptID"], handle.run_id.as_str());
}

#[tokio::test]
async fn unregistered_type_is_suppressed_without_journal_write() {
    let journal = temp_journal();
    let sink = sink(Arc::clone(&journal), real_clock());
    let before = journal.position();
    let event = durable_event("agent_kernel.run_admitted", "fact-internal", 1);
    let receipt = sink.publish_durable(event).await.unwrap();
    // Suppress: no journal identity, no journal record.
    assert!(receipt.journal_identity.is_none());
    assert!(receipt.journal_fact_id.is_none());
    assert!(receipt.cursor.is_none());
    assert_eq!(journal.position(), before);
}

#[tokio::test]
async fn wrong_projection_version_is_suppressed() {
    let journal = temp_journal();
    let sink = sink(Arc::clone(&journal), real_clock());
    let before = journal.position();
    let mut event = durable_event("session.completed", "fact-version", 1);
    event.payload.projection_version = "some-other-version".to_string();
    let receipt = sink.publish_durable(event).await.unwrap();
    assert!(receipt.journal_fact_id.is_none());
    assert_eq!(journal.position(), before);
}

#[tokio::test]
async fn same_key_same_digest_dedups_within_window() {
    let journal = temp_journal();
    let sink = sink(Arc::clone(&journal), real_clock());
    let event = durable_event("session.completed", "fact-dedup", 1);
    let first = sink.publish_durable(event.clone()).await.unwrap();
    let after_first = journal.position();
    let second = sink.publish_durable(event).await.unwrap();
    // Same publish_key + payload_digest returns the original confirmation.
    assert_eq!(first.journal_fact_id, second.journal_fact_id);
    assert_eq!(first.cursor, second.cursor);
    assert_eq!(journal.position(), after_first);
}

#[tokio::test]
async fn same_key_different_payload_conflicts() {
    let journal = temp_journal();
    let sink = sink(Arc::clone(&journal), real_clock());
    let event = durable_event("session.completed", "fact-conflict", 1);
    sink.publish_durable(event.clone()).await.unwrap();
    let mut changed = event.clone();
    changed.payload.wire_payload = serde_json::json!({ "reason": "failed" });
    changed.payload_digest = domain_digest(
        PUBLIC_EVENT_DOMAIN,
        changed.payload.schema_version,
        &serde_json::to_value(&changed.payload).unwrap(),
    )
    .unwrap();
    let error = sink.publish_durable(changed).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::PublishKeyConflict);
}

#[tokio::test]
async fn publication_outside_the_dedup_window_expires() {
    let journal = temp_journal();
    // issued_at far older than the default 24h retention window.
    let old = now_nanos() - 25 * 60 * 60 * 1_000_000_000;
    let sink = sink(Arc::clone(&journal), fixed_clock(old));
    let before = journal.position();
    let event = durable_event("session.completed", "fact-expired", 1);
    let error = sink.publish_durable(event).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::PublishWindowExpired);
    assert_eq!(journal.position(), before);
}
