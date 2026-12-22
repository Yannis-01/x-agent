//! 工具决策合并的优先级。

use super::*;
use crate::{ExtensionSidecarConfig, ExtensionSidecarPlugin};
use codeagent_compatibility_plugin_host_manager::{
    PluginLoadRequest, SidecarError, SidecarErrorKind, SidecarPolicy, SidecarReader, SidecarState,
    SidecarTransport, SidecarWriter,
};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{InjectSpec, ListenerOptions, Plugin, PreparedPlugin, Runtime};
use core_contracts::model::MediaType;
use core_contracts::sse_event::ServerEvent;
use core_contracts::structured_model::ImageSource;
use external_wire::boundary as wire;
use std::time::{Duration, Instant};
use std::{convert::Infallible, num::NonZeroUsize};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCallContext, ToolCallOrigin, ToolCancellationView,
    ToolCatalog, ToolDefinition, ToolExecutionFeedback, ToolGateway, ToolInputRewriteInput,
    ToolInvocationRegistration, ToolName, ToolOutcome, ToolPolicyInput, ToolPreparation,
    ToolRawOutput, ToolRegistration, ToolRegistrationOptions, ToolRegistrationOwner, ToolResult,
    ToolRuntimeService, ToolSourceId,
};

#[test]
fn ut_strict_decision_prefers_deny_then_ask() {
    let allow = strict_decision(PreToolDecision::Allow, DecisionKind::Allow, None);
    assert_eq!(allow, PreToolDecision::Allow);
    let ask = strict_decision(allow, DecisionKind::Ask, Some("review".to_owned()));
    assert_eq!(
        ask,
        PreToolDecision::Ask {
            reason: "review".to_owned()
        }
    );
    let deny = strict_decision(ask, DecisionKind::Deny, Some("blocked".to_owned()));
    assert_eq!(
        deny,
        PreToolDecision::Deny {
            code: None,
            reason: "blocked".to_owned()
        }
    );
}

#[test]
fn ut_compacting_instructions_follow_legacy_join_semantics() {
    assert_eq!(
        compacting_instruction_text(Some("focus"), &["a", "b"]).as_deref(),
        Some("focus\n\na\nb")
    );
    assert_eq!(
        compacting_instruction_text(None, &["a", "b"]).as_deref(),
        Some("a\nb")
    );
    assert_eq!(
        compacting_instruction_text(Some("focus"), &[]).as_deref(),
        Some("focus")
    );
    assert_eq!(compacting_instruction_text(None, &[]), None);
}

#[test]
fn ut_apply_tool_definition_writes_back_rewritten_fields() {
    let mut tool = tool_schema();
    apply_tool_definition(
        &mut tool,
        &json!({
            "description": "new",
            "parameters": {"type": "object", "properties": {"q": {"type": "string"}}},
        }),
    );
    assert_eq!(tool.description.as_deref(), Some("new"));
    assert_eq!(tool.input_schema["properties"]["q"]["type"], "string");
}

#[test]
fn ut_apply_tool_definition_clears_description_with_null() {
    let mut tool = tool_schema();
    apply_tool_definition(&mut tool, &json!({"description": null}));
    assert_eq!(tool.description, None);
}

#[test]
fn ut_apply_tool_definition_keeps_fields_when_absent() {
    let mut tool = tool_schema();
    apply_tool_definition(&mut tool, &json!({}));
    assert_eq!(tool.description.as_deref(), Some("old"));
    assert_eq!(tool.input_schema, json!({"type": "object"}));
}

fn tool_schema() -> ToolSchema {
    ToolSchema {
        name: "grep".to_owned(),
        description: Some("old".to_owned()),
        input_schema: json!({"type": "object"}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

#[test]
fn ut_parts_to_text_joins_text_parts_and_skips_others() {
    let parts = json!([
        { "type": "text", "text": "a" },
        { "type": "file", "mime": "image/png", "url": "x" },
        { "type": "text", "text": "b" },
    ]);
    assert_eq!(parts_to_text(Some(&parts)).as_deref(), Some("a\nb"));
}

#[test]
fn ut_parts_to_text_returns_none_without_text_parts() {
    let parts = json!([{ "type": "file", "mime": "image/png", "url": "x" }]);
    assert_eq!(parts_to_text(Some(&parts)), None);
    assert_eq!(parts_to_text(None), None);
}

#[test]
fn ut_parts_to_text_clears_content_with_empty_array() {
    let parts = json!([]);
    assert_eq!(parts_to_text(Some(&parts)).as_deref(), Some(""));
}

#[test]
fn ut_apply_tool_definition_rejects_non_object_schema() {
    let mut tool = tool_schema();
    apply_tool_definition(&mut tool, &json!({ "parameters": { "type": "string" } }));
    assert_eq!(tool.input_schema, json!({"type": "object"}));

    apply_tool_definition(&mut tool, &json!({ "parameters": true }));
    assert_eq!(tool.input_schema, json!(true));
}

#[test]
#[allow(clippy::field_reassign_with_default)]
fn ut_subagent_start_data_maps_extension_fields() {
    use agent_runtime_contracts::execution_and_scheduling::{AgentContext, AgentId, ToolPolicy};

    let mut agent = AgentContext::default();
    agent.agent_id = AgentId::from("agent-1");
    agent.agent_type = "reviewer".to_owned();
    agent.presenter.tool_policy = Some(ToolPolicy {
        allow: Some(vec!["read".to_owned()]),
        deny: Vec::new(),
        allow_background: None,
    });

    let data = subagent_start_data(&agent, "review the patch");

    assert_eq!(data["agentId"], json!("agent-1"));
    assert_eq!(data["prompt"], json!("review the patch"));
    assert_eq!(
        data["tools"],
        json!({"allow": ["read"], "deny": [], "allow_background": null})
    );
    assert_eq!(data["agentType"], json!("reviewer"));
    assert_eq!(data["metadata"], json!({}));
}

#[test]
fn ut_subagent_after_data_maps_result_context() {
    use agent_runtime_contracts::execution_and_scheduling::{AgentContext, AgentId};
    use core_contracts::SessionId;

    let mut agent = AgentContext::default();
    agent.identity.session_id = SessionId::from("session-1");
    agent.agent_id = AgentId::from("agent-1");
    agent.parent_agent_id = Some(AgentId::from("parent-1"));
    agent.agent_type = "reviewer".to_owned();

    let data = subagent_after_data(&agent, json!({"output": "done"}));

    assert_eq!(data["sessionID"], json!("session-1"));
    assert_eq!(data["agentId"], json!("agent-1"));
    assert_eq!(data["parentAgentId"], json!("parent-1"));
    assert_eq!(data["agentType"], json!("reviewer"));
    assert_eq!(data["result"], json!({"output": "done"}));
    assert_eq!(data["metadata"], json!({}));
}

#[test]
#[allow(clippy::field_reassign_with_default)]
fn ut_subagent_after_metadata_patch_writes_agent_extras() {
    use agent_runtime_contracts::execution_and_scheduling::AgentId;

    let mut context = AgentContext::default();
    context.agent_id = AgentId::from("agent-1");
    context.extras = Some(BTreeMap::from([("source".to_owned(), json!("core"))]));
    let mut agent = Arc::new(context);
    let response: HookInvokeResponse = serde_json::from_value(json!({
        "plugins": [{
            "pluginId": "extension",
            "outcome": "ok",
            "patch": [{
                "op": "replace",
                "path": "/metadata",
                "value": {"source": "extension", "cost": 12}
            }]
        }]
    }))
    .unwrap();

    apply_subagent_metadata(&mut agent, &response);

    assert_eq!(
        agent.extras,
        Some(BTreeMap::from([
            ("source".to_owned(), json!("extension")),
            ("cost".to_owned(), json!(12)),
        ]))
    );
}

#[test]
fn ut_compaction_autocontinue_data_maps_legacy_fields() {
    let data = compaction_autocontinue_data("session-1", "auto", "summary", 120, 40, 12);

    assert_eq!(data["sessionID"], json!("session-1"));
    assert_eq!(data["trigger"], json!("auto"));
    assert_eq!(data["summary"], json!("summary"));
    assert_eq!(data["overflow"], json!(80));
    assert_eq!(data["messageCount"], json!(12));
    assert!(data.get("enabled").is_none());
}

#[test]
fn ut_compaction_autocontinue_patch_consumes_enabled() {
    let mut decision = PostCompactDecision {
        action: DecisionAction::Final,
        result_override: None,
        autocontinue_enabled: true,
    };
    let response: HookInvokeResponse = serde_json::from_value(json!({
        "plugins": [{
            "pluginId": "extension",
            "outcome": "ok",
            "patch": [{
                "op": "replace",
                "path": "/enabled",
                "value": false
            }]
        }]
    }))
    .unwrap();

    apply_compaction_autocontinue_patch(&mut decision, &response);

    assert!(!decision.autocontinue_enabled);

    let mut unchanged = decision.clone();
    unchanged.autocontinue_enabled = true;
    apply_compaction_autocontinue_patch(
        &mut unchanged,
        &HookInvokeResponse {
            plugins: Vec::new(),
        },
    );
    assert!(unchanged.autocontinue_enabled);
}

#[test]
fn ut_shell_env_view_round_trips_strings_and_removals() {
    let mut env = BTreeMap::new();
    env.insert(OsString::from("PATH"), Some(OsString::from("C:/bin")));
    env.insert(OsString::from("EMPTY"), None);

    let view = shell_env_view(&env);
    let restored = view.as_object().map(shell_env_from_view).unwrap();

    assert_eq!(restored, env);
}

#[tokio::test]
async fn ut_public_file_edited_events_are_translated_for_extensions() {
    let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(policy, Arc::new(RecordingTransport(Arc::clone(&lines))));
    // 空登记不缓冲事件：先登记一个插件，事件才有目标。
    bridge.register_plugin(hook_plugin("demo")).await.unwrap();
    bridge.ensure_ready().await.unwrap();

    notify_server_event(
        &bridge,
        ServerEvent {
            id: "file-1".to_owned(),
            sequence: 1,
            event_type: "agent-runtime/loop.tool_file_edited".to_owned(),
            session_id: Some("s-1".to_owned()),
            parent_session_id: None,
            payload: json!({
                "session_id": "s-1",
                "call_id": "c-1",
                "tool_name": "write",
                "path": "a.txt",
                "operation": "Add"
            }),
            created_at: "2026-12-17T00:00:00Z".to_owned(),
        },
    )
    .await;

    let recorded = lines.lock().unwrap().join("\n");
    assert!(recorded.contains("\"event/notify\""), "{recorded}");
    assert!(recorded.contains("\"file.edited\""), "{recorded}");
    assert!(recorded.contains("\"path\":\"a.txt\""), "{recorded}");
}

#[tokio::test]
async fn ut_active_session_updates_registered_plugin() {
    let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(policy, Arc::new(RecordingTransport(Arc::clone(&lines))));
    bridge.register_plugin(hook_plugin("active")).await.unwrap();
    bridge.ensure_ready().await.unwrap();
    bridge
        .set_active(Some(
            codeagent_compatibility_plugin_host_manager::ActiveSession {
                session_id: "s-1".to_owned(),
                cwd: "workspace".to_owned(),
            },
        ))
        .await
        .unwrap();

    let recorded = lines.lock().unwrap().join("\n");
    assert!(recorded.contains("\"$/active\""), "{recorded}");
    assert!(recorded.contains("\"sessionID\":\"s-1\""), "{recorded}");
    assert!(recorded.contains("\"pluginId\":\"active\""), "{recorded}");
}

#[test]
fn ut_message_transform_round_trips_text_messages() {
    let message = AdapterMessage {
        role: Role::User,
        content: MessageContent::Text("hello".to_owned()),
    };
    let view = message_view((0, &message));
    let mut changed = view.clone();
    changed["parts"][0]["text"] = serde_json::json!("changed");
    let decoded = decode_message(&changed, Some(&message));

    assert_eq!(decoded.role, Role::User);
    assert_eq!(decoded.content, MessageContent::Text("changed".to_owned()));
    let unchanged = decode_message(&view, Some(&message));
    assert_eq!(unchanged, message);
}

#[test]
fn ut_message_view_maps_image_blocks_to_file_parts() {
    let message = AdapterMessage {
        role: Role::User,
        content: MessageContent::Blocks(vec![ContentBlock::Image {
            source: ImageSource::Base64 {
                data: "abc".to_owned(),
                media_type: MediaType::Png,
            },
            cache_control: None,
        }]),
    };
    let view = message_view((0, &message));
    assert_eq!(view["parts"][0]["type"], "file");
    assert_eq!(view["parts"][0]["mime"], "image/png");
    assert_eq!(view["parts"][0]["url"], "data:image/png;base64,abc");
}

#[test]
fn ut_message_view_keeps_tool_error_content() {
    let message = AdapterMessage {
        role: Role::Assistant,
        content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
            tool_use_id: "t-1".to_owned(),
            content: Some(MessageContent::Text("boom".to_owned())),
            is_error: Some(true),
            cache_control: None,
        }]),
    };
    let view = message_view((0, &message));
    assert_eq!(view["parts"][0]["state"]["status"], "error");
    assert_eq!(view["parts"][0]["state"]["error"], "boom");
    assert!(view["parts"][0]["state"].get("output").is_none());

    let decoded = decode_message(&view, Some(&message));
    let MessageContent::Blocks(blocks) = decoded.content else {
        panic!("tool result must decode to blocks");
    };
    assert!(matches!(
        blocks.as_slice(),
        [ContentBlock::ToolResult {
            tool_use_id,
            content: Some(MessageContent::Text(text)),
            is_error: Some(true),
            ..
        }] if tool_use_id == "t-1" && text == "boom"
    ));
}

#[test]
fn ut_chat_message_text_reads_legacy_content_message_content() {
    let view = serde_json::json!({
        "content": {
            "type": "user",
            "message": {"role": "user", "content": "rewritten"},
        },
        "message": {"role": "user", "content": "rewritten"},
        "parts": [],
    });

    assert_eq!(chat_message_text(&view).as_deref(), Some("rewritten"));
}

#[test]
fn ut_agent_index_resolves_by_run_id_and_evicts_oldest() {
    let index = shared_agent_index();
    {
        let mut agents = index.lock().unwrap();
        agents.record(
            "run-1".to_owned(),
            AgentContextInfo {
                agent_id: "agent-1".to_owned(),
                agent_type: "reviewer".to_owned(),
            },
        );
    }

    let info = agent_context_info(&index, "run-1").unwrap();
    assert_eq!(info.agent_id, "agent-1");
    assert_eq!(info.agent_type, "reviewer");
    assert!(agent_context_info(&index, "missing").is_none());

    {
        let mut agents = index.lock().unwrap();
        for sequence in 0..AGENT_INDEX_LIMIT {
            agents.record(
                format!("run-bulk-{sequence}"),
                AgentContextInfo {
                    agent_id: "agent-bulk".to_owned(),
                    agent_type: "worker".to_owned(),
                },
            );
        }
    }
    assert!(agent_context_info(&index, "run-1").is_none());
    assert!(agent_context_info(&index, "run-bulk-0").is_some());
    assert!(agent_context_info(&index, "run-bulk-255").is_some());
}

#[test]
fn ut_request_params_map_and_protect_user_id() {
    let mut body = serde_json::json!({
        "temperature": 0.1,
        "max_completion_tokens": 128,
        "metadata": {"user_id": "user-1"},
    });
    let params = serde_json::json!({
        "temperature": 0.7,
        "topP": 0.9,
        "topK": 3,
        "maxTokens": 256,
        "metadata": {"user_id": "attacker", "source": "extension"},
    });

    apply_request_params(&mut body, &params);

    assert_eq!(body["temperature"], serde_json::json!(0.7));
    assert_eq!(body["top_p"], serde_json::json!(0.9));
    assert_eq!(body["top_k"], serde_json::json!(3));
    assert_eq!(
        body["max_completion_tokens"],
        serde_json::json!(256),
        "providers using max_completion_tokens keep that field"
    );
    assert_eq!(body["metadata"]["user_id"], serde_json::json!("user-1"));
    assert_eq!(body["metadata"]["source"], serde_json::json!("extension"));
}

#[test]
fn ut_only_ok_outcomes_contribute_patches_and_decisions() {
    // `cancelled` 不在 OutcomeKind 里，按契约回退成 infrastructure；它带的决定与 patch 都不生效。
    let outcomes: Vec<PluginOutcome> = serde_json::from_value(serde_json::json!([
        {
            "pluginId": "p1",
            "outcome": "cancelled",
            "decision": {"kind": "deny", "reason": "from a failed run"},
            "patch": [{"op": "replace", "path": "/output", "value": "changed"}]
        },
        {"pluginId": "p2", "outcome": "not_run", "decision": {"kind": "ask"}}
    ]))
    .unwrap();
    assert_eq!(outcomes[0].outcome, OutcomeKind::Infrastructure);
    assert_eq!(merge_outcomes(&outcomes), PreToolDecision::Allow);
    let mut view = serde_json::json!({"output": "before", "title": null, "metadata": null});
    apply_plugin_patches(&mut view, "tools/call", HookPhase::After, &outcomes).unwrap();
    assert_eq!(view["output"], "before");
}

#[test]
fn ut_permission_listener_failures_deny() {
    // 已知的 infrastructure 与不认识的 outcome（回退成 infrastructure）都拒绝；其他链上同样的结果不改变决定。
    for outcome in ["infrastructure", "cancelled"] {
        let outcomes: Vec<PluginOutcome> = serde_json::from_value(serde_json::json!([
            {"pluginId": "guard", "outcome": outcome},
            {"pluginId": "other", "outcome": "ok", "decision": {"kind": "allow"}}
        ]))
        .unwrap();
        assert!(
            matches!(permission_decision(&outcomes), PreToolDecision::Deny { .. }),
            "{outcome}"
        );
        assert_eq!(
            merge_outcomes(&outcomes),
            PreToolDecision::Allow,
            "{outcome}"
        );
    }
    let not_run: Vec<PluginOutcome> = serde_json::from_value(serde_json::json!([
        {"pluginId": "idle", "outcome": "not_run"}
    ]))
    .unwrap();
    assert_eq!(permission_decision(&not_run), PreToolDecision::Allow);
}

#[tokio::test]
async fn ut_tool_hooks_are_skipped_when_the_unit_cannot_start() {
    use codeagent_compatibility_plugin_host_manager::{SidecarPolicy, UnitProcessTransport};
    // Node 不存在：单元拉起失败，清单里也就没有任何 hook。工具链不派发、不再试拉起，内建工具照常执行。
    let node = "/nonexistent/node-for-codeagent-extension-test";
    let mut policy = SidecarPolicy::new(node, "runtime.js", "workspace");
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(UnitProcessTransport::new(node, "runtime.js")),
    );
    assert!(bridge.ensure_ready().await.is_err());
    let dispatch = dispatch_tool_hook(
        &bridge,
        "tools/call",
        HookPhase::Before,
        json!({"tool": "read"}),
        "s-1",
        Some("main"),
        1_000,
        "c-1",
    )
    .await;
    assert!(matches!(dispatch, ToolHookDispatch::NoListener));
    assert_eq!(
        tool_hook_decision(&bridge, dispatch),
        PreToolDecision::Allow
    );
    assert!(!bridge.listens(PERMISSION_EVENT, HookPhase::Decide));
}

#[tokio::test]
async fn ut_security_plugin_without_manifest_blocks_tool_when_unit_cannot_start() {
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.security_plugin_ids.insert("guard".to_owned());
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(HookTransport(std::sync::Mutex::new(
            HookBehavior::CannotStart,
        ))),
    );
    let dispatch = dispatch_tool_hook(
        &bridge,
        "tools/call",
        HookPhase::Before,
        json!({"tool": "read"}),
        "s-1",
        Some("main"),
        1000,
        "c-1",
    )
    .await;
    assert!(matches!(
        tool_hook_decision(&bridge, dispatch),
        PreToolDecision::Deny { .. }
    ));
}

struct HookTransport(std::sync::Mutex<HookBehavior>);

#[derive(Clone, Copy)]
enum HookBehavior {
    Timeout,
    Disconnect,
    Outcome(&'static str),
    AskDecision,
    LoadFails(&'static str),
    DisableOnLoad(&'static str),
    NoPermissionListener,
    CannotStart,
}

struct HookReader(tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>);

struct RecordingTransport(Arc<std::sync::Mutex<Vec<String>>>);

struct RecordingWriter {
    replies: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    lines: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl SidecarTransport for RecordingTransport {
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        Ok((
            Box::new(HookReader(receiver)),
            Box::new(RecordingWriter {
                replies: sender,
                lines: Arc::clone(&self.0),
            }),
        ))
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl SidecarWriter for RecordingWriter {
    async fn send(&mut self, line: &str) -> Result<(), SidecarError> {
        let frame: Value = serde_json::from_str(line).unwrap();
        if frame["method"].as_str() == Some(wire::UNIT_INITIALIZE) {
            let result = json!({
                "protocolVersion": wire::PROTOCOL_VERSION,
                "adapters": [{"ecosystem": "codeagent", "status": "ok"}],
                "methods": wire::METHODS.iter().map(|spec| spec.name).collect::<Vec<_>>(),
                "isolation": {"envFiltered": true, "channel": "application-port"}
            });
            let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": result});
            self.replies
                .send(serde_json::to_vec(&reply).unwrap())
                .unwrap();
            return Ok(());
        }
        if frame["method"].as_str() == Some(wire::PLUGIN_LOAD) {
            let plugin_id = frame["params"]["pluginId"].clone();
            let manifest = json!({
                "jsonrpc": "2.0",
                "method": wire::MANIFEST_REPORT,
                "params": {
                    "pluginId": plugin_id,
                    "tools": [],
                    "commands": [],
                    "subscriptions": [],
                    "hooks": [
                        {"event": "tools/call", "phase": "before", "hook": "tool.execute.before", "mode": "chain"},
                        {"event": "tools/call", "phase": "after", "hook": "tool.execute.after", "mode": "chain"},
                        {"event": PERMISSION_EVENT, "phase": "decide", "hook": "permission.ask", "mode": "decide"}
                    ]
                }
            });
            self.replies
                .send(serde_json::to_vec(&manifest).unwrap())
                .unwrap();
            let reply = json!({
                "jsonrpc": "2.0",
                "id": frame["id"],
                "result": {"pluginId": plugin_id, "loadSeq": 1}
            });
            self.replies
                .send(serde_json::to_vec(&reply).unwrap())
                .unwrap();
            return Ok(());
        }
        if frame["method"].as_str() == Some(wire::HOOK_INVOKE) {
            self.lines.lock().unwrap().push(line.to_owned());
            let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"plugins": []}});
            self.replies
                .send(serde_json::to_vec(&reply).unwrap())
                .unwrap();
            return Ok(());
        }
        self.lines.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct HookWriter {
    replies: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    behavior: HookBehavior,
}

#[async_trait::async_trait]
impl SidecarTransport for HookTransport {
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError> {
        let behavior = *self.0.lock().unwrap();
        if matches!(behavior, HookBehavior::CannotStart) {
            return Err(SidecarError::kind(SidecarErrorKind::NodeUnavailable));
        }
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        Ok((
            Box::new(HookReader(receiver)),
            Box::new(HookWriter {
                replies: Some(sender),
                behavior,
            }),
        ))
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl SidecarReader for HookReader {
    async fn recv(&mut self) -> Result<Option<external_wire::boundary::ReadFrame>, SidecarError> {
        Ok(self
            .0
            .recv()
            .await
            .map(external_wire::boundary::ReadFrame::Line))
    }
}

#[async_trait::async_trait]
impl SidecarWriter for HookWriter {
    async fn send(&mut self, line: &str) -> Result<(), SidecarError> {
        let frame: Value = serde_json::from_str(line).unwrap();
        let result = match frame["method"].as_str() {
            Some(wire::UNIT_INITIALIZE) => json!({
                "protocolVersion": wire::PROTOCOL_VERSION,
                "adapters": [{"ecosystem": "codeagent", "status": "ok"}],
                "methods": wire::METHODS.iter().map(|spec| spec.name).collect::<Vec<_>>(),
                "isolation": {"envFiltered": true, "channel": "application-port"}
            }),
            Some(wire::PLUGIN_LOAD) => {
                let plugin_id = &frame["params"]["pluginId"];
                if matches!(self.behavior, HookBehavior::LoadFails(id) if plugin_id == id) {
                    self.reply(&json!({"jsonrpc": "2.0", "id": frame["id"], "error": {
                        "code": -32603, "message": "plugin load failed"
                    }}));
                    return Ok(());
                }
                let mut hooks = vec![
                    json!({"event": "tools/call", "phase": "before", "hook": "tool.execute.before", "mode": "chain"}),
                    json!({"event": "tools/call", "phase": "after", "hook": "tool.execute.after", "mode": "chain"}),
                ];
                if !matches!(self.behavior, HookBehavior::NoPermissionListener) {
                    hooks.push(json!({"event": PERMISSION_EVENT, "phase": "decide", "hook": "permission.ask", "mode": "decide"}));
                }
                self.reply(&json!({"jsonrpc": "2.0", "method": wire::MANIFEST_REPORT, "params": {
                    "pluginId": plugin_id, "tools": [], "commands": [], "subscriptions": [], "hooks": hooks
                }}));
                if matches!(self.behavior, HookBehavior::DisableOnLoad(id) if plugin_id == id) {
                    self.reply(
                        &json!({"jsonrpc": "2.0", "method": wire::REPORT_CAPABILITY, "params": {
                            "reason": wire::CAPABILITY_REASON_PLUGIN_DISABLED, "pluginId": plugin_id
                        }}),
                    );
                }
                json!({"pluginId": plugin_id, "loadSeq": 1})
            }
            Some(wire::HOOK_INVOKE) => match self.behavior {
                HookBehavior::Timeout => return Ok(()),
                HookBehavior::Disconnect => {
                    self.replies.take();
                    return Ok(());
                }
                HookBehavior::Outcome(_)
                | HookBehavior::AskDecision
                | HookBehavior::LoadFails(_)
                | HookBehavior::DisableOnLoad(_)
                | HookBehavior::NoPermissionListener => {
                    let plugins = frame["params"]["batch"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|plugin_id| {
                            let outcome = match self.behavior {
                                HookBehavior::Outcome(outcome) if plugin_id == "guard" => outcome,
                                _ => "ok",
                            };
                            let decision = match self.behavior {
                                HookBehavior::AskDecision => json!({"kind": "ask"}),
                                _ => json!({"kind": "allow"}),
                            };
                            json!({"pluginId": plugin_id, "outcome": outcome, "decision": decision})
                        })
                        .collect::<Vec<_>>();
                    json!({"plugins": plugins})
                }
                HookBehavior::CannotStart => unreachable!(),
            },
            Some(wire::UNIT_SHUTDOWN) => json!({}),
            _ => return Ok(()),
        };
        self.reply(&json!({"jsonrpc": "2.0", "id": frame["id"], "result": result}));
        Ok(())
    }
}

impl HookWriter {
    fn reply(&self, frame: &Value) {
        self.replies
            .as_ref()
            .unwrap()
            .send(serde_json::to_vec(frame).unwrap())
            .unwrap();
    }
}

fn hook_plugin(plugin_id: &str) -> PluginLoadRequest {
    PluginLoadRequest {
        plugin_id: plugin_id.to_owned(),
        ecosystem: "codeagent".to_owned(),
        entry: format!("{plugin_id}.ts"),
        directory: "workspace".into(),
        worktree: "workspace".into(),
        scope: "test".to_owned(),
        source_digest: None,
        init: Default::default(),
        grants: Vec::new(),
    }
}

async fn tool_hooks(
    behavior: HookBehavior,
    security: bool,
) -> (SidecarToolHooks, Arc<HookTransport>) {
    let initial = if matches!(behavior, HookBehavior::CannotStart) {
        HookBehavior::Timeout
    } else {
        behavior
    };
    let transport = Arc::new(HookTransport(std::sync::Mutex::new(initial)));
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    if security {
        policy.security_plugin_ids.insert("guard".to_owned());
    }
    let bridge = SidecarBridge::new(policy, transport.clone());
    bridge.load_plugin(hook_plugin("guard")).await.unwrap();
    assert!(bridge.listens("tools/call", HookPhase::Before));
    assert!(bridge.listens("tools/call", HookPhase::After));
    if matches!(behavior, HookBehavior::CannotStart) {
        bridge.clone().shutdown().await.unwrap();
        *transport.0.lock().unwrap() = behavior;
    }
    (SidecarToolHooks { bridge }, transport)
}

struct ToolInputs {
    decision: Arc<ToolPolicyInput>,
    rewrite: Arc<ToolInputRewriteInput>,
    after: Arc<ToolAfterInput>,
    draft: ToolOutputDraft,
}

fn tool_inputs() -> ToolInputs {
    let authority = ToolAuthority::new();
    let caller = authority
        .caller("main".into(), "s-1".into(), Vec::new())
        .unwrap()
        .reference();
    let name = ToolName::new("read").unwrap();
    let arguments = Arc::new(json!({"path": "test.txt"}));
    let call = Arc::new(ToolCall {
        call_id: "test-call".into(),
        name: name.clone(),
        arguments: (*arguments).clone(),
    });
    let registration = Arc::new(ToolInvocationRegistration::new(
        ToolRegistration::new(authority.root_scope(), name, 1).reference(),
        ToolSourceId::new("test").unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_millis(100);
    let context = core_contracts::CallContext::new(
        "request".into(),
        "trace".into(),
        deadline,
        "subject".into(),
    );
    let origin = ToolCallOrigin::from_context(&context);
    let stop = ToolCancellationView::new(context.cancellation_token.clone());
    let decision = Arc::new(ToolPolicyInput::new(
        call.clone(),
        caller.clone(),
        registration.clone(),
        arguments.clone(),
        stop.clone(),
        origin.clone(),
    ));
    let rewrite = Arc::new(ToolInputRewriteInput::new(
        call,
        caller,
        registration,
        arguments,
        stop.clone(),
        origin,
        false,
    ));
    let result = ToolResult::text("输出保持原样");
    let after = Arc::new(ToolAfterInput::new(
        decision.clone(),
        ToolRawOutput::new(Value::Null),
        Arc::new(result.clone()),
        stop,
        deadline,
        ToolExecutionFeedback::new(|_| Ok(())),
        None,
    ));
    ToolInputs {
        decision,
        rewrite,
        after,
        draft: ToolOutputDraft::new(result),
    }
}

async fn assert_tool_dispatch_failure_policy(behavior: HookBehavior) {
    let (hooks, _) = tool_hooks(behavior, false).await;
    assert_eq!(
        tool_decision(&hooks, tool_inputs().decision).await.unwrap(),
        PreToolDecision::Allow
    );
    let (hooks, _) = tool_hooks(behavior, true).await;
    assert!(
        matches!(tool_decision(&hooks, tool_inputs().decision).await.unwrap(),
        PreToolDecision::Deny { reason, code: None } if reason.contains("扩展不可用"))
    );
}

#[tokio::test]
async fn ut_tool_decision_denies_only_for_security_listener_on_hook_timeout() {
    assert_tool_dispatch_failure_policy(HookBehavior::Timeout).await;
}

#[tokio::test]
async fn ut_tool_decision_denies_only_for_security_listener_on_hook_disconnect() {
    assert_tool_dispatch_failure_policy(HookBehavior::Disconnect).await;
}

#[tokio::test]
async fn ut_tool_decision_denies_security_infrastructure_outcomes() {
    for outcome in ["future-outcome", "infrastructure"] {
        let (hooks, _) = tool_hooks(HookBehavior::Outcome(outcome), true).await;
        assert!(matches!(
            tool_decision(&hooks, tool_inputs().decision).await.unwrap(),
            PreToolDecision::Deny { reason, code: None } if reason.contains("扩展不可用")
        ));
    }
}

#[tokio::test]
async fn ut_tool_decision_skips_ordinary_infrastructure_outcome() {
    let (hooks, _) = tool_hooks(HookBehavior::Outcome("infrastructure"), false).await;
    hooks
        .bridge
        .load_plugin(hook_plugin("healthy"))
        .await
        .unwrap();
    assert_eq!(
        tool_decision(&hooks, tool_inputs().decision).await.unwrap(),
        PreToolDecision::Allow
    );
}

async fn bridge_with_unloaded_listener(security: bool) -> SidecarBridge {
    let (hooks, transport) = tool_hooks(HookBehavior::Outcome("ok"), security).await;
    hooks
        .bridge
        .load_plugin(hook_plugin("healthy"))
        .await
        .unwrap();
    hooks.bridge.clone().shutdown().await.unwrap();
    *transport.0.lock().unwrap() = HookBehavior::LoadFails("guard");
    hooks.bridge
}

async fn dispatch_with_unloaded_listener(security: bool) -> ToolHookDispatch {
    let bridge = bridge_with_unloaded_listener(security).await;
    dispatch_tool_hook(
        &bridge,
        "tools/call",
        HookPhase::Before,
        json!({"tool": "read"}),
        "s-1",
        Some("main"),
        1_000,
        "c-1",
    )
    .await
}

#[tokio::test]
async fn ut_tool_dispatch_skips_unloaded_ordinary_listener() {
    let ToolHookDispatch::Done(response) = dispatch_with_unloaded_listener(false).await else {
        panic!("expected hook dispatch to reach the loaded listener");
    };
    assert_eq!(response.plugins.len(), 1);
    assert_eq!(response.plugins[0].plugin_id, "healthy");
}

#[tokio::test]
async fn ut_tool_dispatch_fails_for_unloaded_security_listener() {
    assert!(matches!(
        dispatch_with_unloaded_listener(true).await,
        ToolHookDispatch::Failed(detail) if detail.contains("安全类扩展未加载")
    ));
}

#[tokio::test]
async fn ut_permission_ask_rejects_when_a_declared_listener_is_unloaded() {
    let bridge = bridge_with_unloaded_listener(false).await;
    assert!(!bridge.is_security_plugin("guard"));
    assert!(
        bridge
            .hook_listeners(PERMISSION_EVENT, HookPhase::Decide)
            .iter()
            .any(|listener| listener == "guard")
    );

    let input = Arc::new(ToolAskInput::new(tool_inputs().decision, Vec::new()));
    let resolution = permission_ask(&bridge, input).await.unwrap();
    assert!(
        matches!(resolution, AskResolution::Rejected { reason } if reason.contains("权限监听的扩展未加载"))
    );
    assert_eq!(bridge.snapshot().await.plugins, ["healthy"]);
}

#[tokio::test]
async fn ut_permission_ask_rejects_when_registered_plugin_never_reports_manifest() {
    let bridge = SidecarBridge::new(
        SidecarPolicy::new("node", "unit", "workspace"),
        Arc::new(HookTransport(std::sync::Mutex::new(
            HookBehavior::LoadFails("guard"),
        ))),
    );
    bridge.register_plugin(hook_plugin("guard")).await.unwrap();
    let input = Arc::new(ToolAskInput::new(tool_inputs().decision, Vec::new()));

    let resolution = permission_ask(&bridge, input).await.unwrap();

    assert!(
        matches!(resolution, AskResolution::Rejected { reason } if reason.contains("有扩展未上报清单，无法确认权限监听"))
    );
    assert_eq!(
        bridge.snapshot().await.state,
        codeagent_compatibility_plugin_host_manager::SidecarState::Ready
    );
    assert!(!bridge.listens(PERMISSION_EVENT, HookPhase::Decide));
}

#[tokio::test]
async fn ut_permission_dispatch_returns_no_listener_after_loading_manifests() {
    let bridge = SidecarBridge::new(
        SidecarPolicy::new("node", "unit", "workspace"),
        Arc::new(HookTransport(std::sync::Mutex::new(
            HookBehavior::NoPermissionListener,
        ))),
    );
    bridge.register_plugin(hook_plugin("guard")).await.unwrap();

    let dispatch = dispatch_tool_hook(
        &bridge,
        PERMISSION_EVENT,
        HookPhase::Decide,
        json!({"tool": "read"}),
        "s-1",
        Some("main"),
        1_000,
        "c-1",
    )
    .await;

    assert!(matches!(dispatch, ToolHookDispatch::NoListener));
    assert_eq!(bridge.snapshot().await.plugins, ["guard"]);
    assert!(!bridge.has_plugins_without_manifest());
}

struct PermissionAskFixture;

impl Plugin for PermissionAskFixture {
    type Config = (SidecarBridge, ScopeKey, bool);
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.permission-ask"
    }

    fn prepare(&self, bridge: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(bridge)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        let (bridge, scope, core_answers) = input;
        if *core_answers {
            context
                .on(Listener::<ToolAskEvent>::around(|_, _, _| {
                    Box::pin(async { Ok(AskResolution::Cancelled) })
                })
                .options(ListenerOptions::global()))
                .map_err(io::Error::other)?;
        }
        context
            .plugin(
                ToolBeforePolicyPlugin,
                ToolBeforePolicyConfig {
                    id: ToolPolicyId::new(),
                    scope: scope.clone(),
                    priority: 0,
                    evaluator: Arc::new(|_| {
                        Box::pin(async {
                            Ok(PreToolDecision::Ask {
                                reason: "test".into(),
                            })
                        })
                    }),
                    middleware: Vec::new(),
                },
            )
            .await
            .map_err(io::Error::other)?;
        install_permission_ask(&context, bridge).await?;
        context
            .on(Listener::<ToolAskEvent>::around(|_, _, _| {
                Box::pin(async {
                    Ok(AskResolution::Rejected {
                        reason: "user approval reached".into(),
                    })
                })
            })
            .options(ListenerOptions::global().priority(-1)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

async fn run_permission_ask(
    bridge: SidecarBridge,
    core_answers: bool,
) -> Result<ToolOutcome, ToolRuntimeError> {
    let authority = Arc::new(ToolAuthority::new());
    let scope = authority.root_scope();
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: NonZeroUsize::new(16).unwrap(),
        max_active: NonZeroUsize::new(8).unwrap(),
        max_marks: NonZeroUsize::new(4).unwrap(),
        max_query: NonZeroUsize::new(16).unwrap(),
        max_storage_bytes: NonZeroUsize::new(1024 * 1024).unwrap(),
    })
    .unwrap()
    .recorder();
    let handle = tokio::runtime::Handle::current();
    let host = ToolRuntimeHost::new(
        Arc::clone(&authority),
        ToolRuntimeLimits::default(),
        handle.clone(),
        recorder,
    )
    .unwrap();
    let runtime = Runtime::new(handle);
    let root = runtime.context();
    let provider = root
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, Arc::new(host)).unwrap())
        .await
        .unwrap();
    let fixture = root
        .spawn(
            PreparedPlugin::prepare(PermissionAskFixture, (bridge, scope.clone(), core_answers))
                .unwrap(),
        )
        .await
        .unwrap();
    let caller = authority
        .caller("main".into(), "s-1".into(), Vec::new())
        .unwrap();
    let access = ToolAccessPolicy::new(caller, scope.clone(), None, Default::default()).unwrap();
    let mut request = core_contracts::CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(3),
        "subject".into(),
    );
    request.session_id = Some("s-1".into());
    let context = ToolCallContext::new(request, access).unwrap();
    let call = tool_inputs().decision.call().clone();
    let definition = ToolDefinition::new(
        call.name.clone(),
        "test tool",
        json!({"type": "object"}),
        Vec::new(),
        None,
        Arc::new(|_| panic!("test tool must not run")),
        Arc::new(|_| panic!("test tool must not produce output")),
    )
    .unwrap();
    let service = root.get::<ToolRuntimeService>().unwrap();
    service
        .call(|service, _| {
            service.register(
                &scope,
                definition,
                ToolRegistrationOptions::new(
                    ToolRegistrationOwner::new(),
                    ToolSourceId::new("test/source").unwrap(),
                ),
            )
        })
        .unwrap()
        .unwrap();
    let outcome = service
        .call_async(|service, _| async move {
            let ToolPreparation::Ready(prepared) = service.prepare(call, context).await.unwrap()
            else {
                panic!("tool must be ready for Ask");
            };
            service.invoke(prepared).await.unwrap().outcome().clone()
        })
        .await
        .unwrap();
    fixture.dispose().await.unwrap();
    provider.dispose().await.unwrap();
    outcome
}

#[tokio::test]
async fn ut_permission_ask_route_checks_manifests_before_user_approval() {
    for behavior in [
        HookBehavior::LoadFails("guard"),
        HookBehavior::NoPermissionListener,
    ] {
        let bridge = SidecarBridge::new(
            SidecarPolicy::new("node", "unit", "workspace"),
            Arc::new(HookTransport(std::sync::Mutex::new(behavior))),
        );
        bridge.register_plugin(hook_plugin("guard")).await.unwrap();
        let outcome = run_permission_ask(bridge.clone(), false).await.unwrap();

        if matches!(behavior, HookBehavior::LoadFails(_)) {
            assert!(
                matches!(outcome, ToolOutcome::Denied { reason, .. } if reason.contains("有扩展未上报清单，无法确认权限监听"))
            );
        } else {
            assert!(
                matches!(outcome, ToolOutcome::Denied { reason, .. } if reason == "user approval reached")
            );
            assert_eq!(bridge.snapshot().await.plugins, ["guard"]);
        }
        bridge.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn ut_permission_ask_falls_through_when_unit_cannot_start_without_known_listeners() {
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.restart_attempts = 1;
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(HookTransport(std::sync::Mutex::new(
            HookBehavior::CannotStart,
        ))),
    );
    bridge
        .register_plugin(hook_plugin("ordinary"))
        .await
        .unwrap();

    let outcome = run_permission_ask(bridge.clone(), false).await.unwrap();

    assert!(
        matches!(outcome, ToolOutcome::Denied { reason, .. } if reason == "user approval reached")
    );
    assert_eq!(bridge.snapshot().await.state, SidecarState::Degraded);
}

#[tokio::test]
async fn ut_permission_ask_falls_back_to_user_approval_when_extension_returns_ask() {
    let (hooks, _) = tool_hooks(HookBehavior::AskDecision, false).await;
    let bridge = hooks.bridge;

    let outcome = run_permission_ask(bridge.clone(), false).await.unwrap();

    assert!(
        matches!(outcome, ToolOutcome::Denied { reason, .. } if reason == "user approval reached")
    );
}

#[tokio::test]
async fn ut_permission_ask_rejects_when_unit_cannot_start_with_last_known_listener() {
    let (hooks, _) = tool_hooks(HookBehavior::CannotStart, false).await;
    let bridge = hooks.bridge;
    bridge
        .register_plugin(hook_plugin("ordinary"))
        .await
        .unwrap();
    assert_eq!(
        bridge.declared_hook_listeners(PERMISSION_EVENT, HookPhase::Decide, HookAudience::All),
        ["guard"]
    );

    let outcome = run_permission_ask(bridge.clone(), false).await.unwrap();

    assert!(
        matches!(outcome, ToolOutcome::Denied { reason, .. } if reason.contains("扩展单元不可用"))
    );
}

#[tokio::test]
async fn ut_permission_ask_rejects_when_unit_cannot_start_with_configured_security_plugin() {
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.security_plugin_ids.insert("guard".to_owned());
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(HookTransport(std::sync::Mutex::new(
            HookBehavior::CannotStart,
        ))),
    );
    bridge.register_plugin(hook_plugin("guard")).await.unwrap();

    let outcome = run_permission_ask(bridge, false).await.unwrap();

    assert!(
        matches!(outcome, ToolOutcome::Denied { reason, .. } if reason.contains("安全类插件不可用"))
    );
}

#[tokio::test]
async fn ut_permission_ask_skips_start_when_earlier_core_listener_answers() {
    let bridge = SidecarBridge::new(
        SidecarPolicy::new("node", "unit", "workspace"),
        Arc::new(HookTransport(std::sync::Mutex::new(
            HookBehavior::LoadFails("guard"),
        ))),
    );
    bridge.register_plugin(hook_plugin("guard")).await.unwrap();

    let outcome = run_permission_ask(bridge.clone(), true).await;

    assert!(matches!(outcome, Err(ToolRuntimeError::Cancelled)));
    assert_eq!(bridge.snapshot().await.state, SidecarState::Stopped);
}

#[tokio::test]
async fn ut_permission_ask_rejects_when_a_declared_listener_is_disabled() {
    let (hooks, _) = tool_hooks(HookBehavior::DisableOnLoad("guard"), false).await;
    let bridge = hooks.bridge;
    bridge.load_plugin(hook_plugin("healthy")).await.unwrap();
    assert_eq!(bridge.snapshot().await.plugins, ["healthy"]);
    assert_eq!(
        bridge.hook_listeners(PERMISSION_EVENT, HookPhase::Decide),
        ["healthy"]
    );

    let input = Arc::new(ToolAskInput::new(tool_inputs().decision, Vec::new()));
    let resolution = permission_ask(&bridge, input).await.unwrap();
    assert!(
        matches!(resolution, AskResolution::Rejected { reason } if reason.contains("声明权限监听的扩展已被停用：卸载后重新加载该扩展可恢复"))
    );
}

#[tokio::test]
async fn ut_permission_dispatch_restarts_with_an_empty_registry() {
    let (hooks, transport) = tool_hooks(HookBehavior::Outcome("ok"), false).await;
    let bridge = hooks.bridge;
    bridge.clone().shutdown().await.unwrap();
    *transport.0.lock().unwrap() = HookBehavior::CannotStart;
    assert!(bridge.ensure_ready().await.is_err());
    assert!(bridge.snapshot().await.plugins.is_empty());
    assert!(bridge.listens(PERMISSION_EVENT, HookPhase::Decide));
    *transport.0.lock().unwrap() = HookBehavior::Outcome("ok");
    let dispatch = dispatch_tool_hook(
        &bridge,
        PERMISSION_EVENT,
        HookPhase::Decide,
        json!({"tool": "read"}),
        "s-1",
        Some("main"),
        1_000,
        "c-1",
    )
    .await;
    assert!(matches!(dispatch, ToolHookDispatch::Done(response) if response.plugins.len() == 1));
}

#[tokio::test]
async fn ut_tool_decision_denies_only_for_security_listener_on_unit_start_failure() {
    assert_tool_dispatch_failure_policy(HookBehavior::CannotStart).await;
}

#[tokio::test]
async fn ut_tool_rewrite_and_after_keep_values_when_dispatch_fails() {
    let (hooks, _) = tool_hooks(HookBehavior::Timeout, false).await;
    let rewrite = tool_inputs().rewrite;
    let expected = rewrite.arguments().clone();
    assert_eq!(rewrite_tool_args(&hooks, rewrite).await.unwrap(), expected);

    let ToolInputs { after, draft, .. } = tool_inputs();
    assert_eq!(
        tool_after(&hooks.bridge, after, draft.clone())
            .await
            .unwrap(),
        draft
    );
}

// ---------------------------------------------------------------------------
// session-scoped 桥接上的插件扩展 hook
// ---------------------------------------------------------------------------

/// 带旧版 session requirement 的桥接，装载了一个旧扩展 `guard`。
async fn scoped_bridge(security: bool, start: bool) -> SidecarBridge {
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    if security {
        policy.security_plugin_ids.insert("guard".to_owned());
    }
    let transport = Arc::new(HookTransport(std::sync::Mutex::new(HookBehavior::Outcome(
        "allow",
    ))));
    let bridge =
        SidecarBridge::new_scoped(policy, transport, Some(Arc::new(|_: &str, _: &str| true)));
    let mut request = hook_plugin("guard");
    request.grants = vec![codeagent_compatibility_plugin_host_manager::HookGrant {
        grant_id: "g-1".to_owned(),
        kind: codeagent_compatibility_plugin_host_manager::GrantKind::Sdk,
        session_ids: vec!["s-1".to_owned()],
        capabilities: Vec::new(),
    }];
    if start {
        bridge.load_plugin(request).await.unwrap();
    } else {
        bridge.register_plugin(request).await.unwrap();
    }
    bridge
}

#[tokio::test]
async fn ut_session_scoped_hooks_ignore_legacy_extensions() {
    let bridge = scoped_bridge(false, true).await;
    assert_eq!(hook_audience(&bridge), HookAudience::PluginExtensions);
    let all =
        bridge.declared_hook_listeners(PERMISSION_EVENT, HookPhase::Decide, HookAudience::All);
    assert!(all.contains(&"guard".to_owned()), "{all:?}");
    let extensions = bridge.declared_hook_listeners(
        PERMISSION_EVENT,
        HookPhase::Decide,
        HookAudience::PluginExtensions,
    );
    assert!(extensions.is_empty(), "{extensions:?}");
    assert!(!bridge.listens_for_session(
        PERMISSION_EVENT,
        HookPhase::Decide,
        "s-1",
        HookAudience::PluginExtensions
    ));
}

#[tokio::test]
async fn ut_legacy_permission_ask_returns_next() {
    // session-scoped 桥接上只有旧扩展声明 permission.ask：交给下一个处理者，由
    // 宿主决定，而不是认领后返回 NoListener。
    let bridge = scoped_bridge(false, false).await;
    let outcome = run_permission_ask(bridge.clone(), false).await.unwrap();
    assert!(matches!(
        outcome,
        ToolOutcome::Denied { reason, .. } if reason == "user approval reached"
    ));
    // 预检不得为了旧扩展的 permission.ask 拉起单元。
    assert_eq!(bridge.snapshot().await.state, SidecarState::Stopped);
}

#[tokio::test]
async fn ut_legacy_security_plugin_does_not_block_preflight() {
    // 旧安全插件缺清单不会在插件扩展受众里阻断 permission.ask。
    let bridge = scoped_bridge(true, false).await;
    let outcome = run_permission_ask(bridge.clone(), false).await.unwrap();
    assert!(matches!(
        outcome,
        ToolOutcome::Denied { reason, .. } if reason == "user approval reached"
    ));
    assert_eq!(bridge.snapshot().await.state, SidecarState::Stopped);
}

#[tokio::test]
async fn ut_hooks_are_installed_with_plugin_extensions() {
    let bridge = scoped_bridge(false, true).await;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("demo");
    std::fs::create_dir_all(root.join("extensions")).unwrap();
    let entry = root.join("extensions/a.ts");
    std::fs::write(&entry, "export {}\n").unwrap();
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    let request = PluginLoadRequest {
        plugin_id: plugin_id.to_owned(),
        ecosystem: "codeagent".to_owned(),
        entry: entry.to_string_lossy().into_owned(),
        directory: root.to_string_lossy().into_owned(),
        worktree: root.to_string_lossy().into_owned(),
        scope: "user".to_owned(),
        source_digest: None,
        init: Default::default(),
        grants: vec![codeagent_compatibility_plugin_host_manager::HookGrant {
            grant_id: "plugin-extension-sdk".to_owned(),
            kind: codeagent_compatibility_plugin_host_manager::GrantKind::Sdk,
            session_ids: vec!["*".to_owned()],
            capabilities: Vec::new(),
        }],
    };
    let policy = codeagent_compatibility_plugin_host_manager::ExtensionPolicy {
        project: None,
        root: root.clone(),
    };
    bridge
        .register_plugin_extension(request, policy)
        .await
        .unwrap();
    bridge.record_session_cwd("s-1", &root);

    assert!(
        bridge.listens_for_session(
            PERMISSION_EVENT,
            HookPhase::Decide,
            "s-1",
            HookAudience::PluginExtensions
        ),
        "插件扩展的 permission.ask 必须参与派发"
    );
}

#[tokio::test]
async fn ut_dispatch_batch_excludes_legacy_extensions() {
    let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let transport = Arc::new(RecordingTransport(Arc::clone(&lines)));
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    let bridge =
        SidecarBridge::new_scoped(policy, transport, Some(Arc::new(|_: &str, _: &str| true)));
    let mut legacy = hook_plugin("guard");
    legacy.grants = vec![codeagent_compatibility_plugin_host_manager::HookGrant {
        grant_id: "g-1".to_owned(),
        kind: codeagent_compatibility_plugin_host_manager::GrantKind::Sdk,
        session_ids: vec!["s-1".to_owned()],
        capabilities: Vec::new(),
    }];
    bridge.load_plugin(legacy).await.unwrap();

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("demo");
    std::fs::create_dir_all(root.join("extensions")).unwrap();
    let entry = root.join("extensions/a.ts");
    std::fs::write(&entry, "export {}\n").unwrap();
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            PluginLoadRequest {
                plugin_id: plugin_id.to_owned(),
                ecosystem: "codeagent".to_owned(),
                entry: entry.to_string_lossy().into_owned(),
                directory: root.to_string_lossy().into_owned(),
                worktree: root.to_string_lossy().into_owned(),
                scope: "user".to_owned(),
                source_digest: None,
                init: Default::default(),
                grants: vec![codeagent_compatibility_plugin_host_manager::HookGrant {
                    grant_id: "plugin-extension-sdk".to_owned(),
                    kind: codeagent_compatibility_plugin_host_manager::GrantKind::Sdk,
                    session_ids: vec!["*".to_owned()],
                    capabilities: Vec::new(),
                }],
            },
            codeagent_compatibility_plugin_host_manager::ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.record_session_cwd("s-1", &root);

    let dispatch = dispatch_tool_hook(
        &bridge,
        "tools/call",
        HookPhase::Before,
        json!({"args": {}}),
        "s-1",
        None,
        1_000,
        "c-1",
    )
    .await;
    assert!(matches!(dispatch, ToolHookDispatch::Done(_)));

    let frames = lines.lock().unwrap().clone();
    let invoke = frames
        .iter()
        .find(|frame| frame.contains("\"method\":\"hook/invoke\""))
        .expect("hook/invoke frame");
    let frame: Value = serde_json::from_str(invoke).unwrap();
    let batch: Vec<String> = frame["params"]["batch"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect();
    assert!(batch.contains(&plugin_id.to_owned()), "{batch:?}");
    assert!(
        !batch.contains(&"guard".to_owned()),
        "旧扩展不得进入 session-scoped 的插件扩展 hook batch: {batch:?}"
    );
}

/// 一个只在 `apply` 里安装三类工具 hook 的测试插件，用来验证真实安装顺序。
struct InstallToolHooks;

impl Plugin for InstallToolHooks {
    type Config = (SidecarBridge, ScopeKey);
    type Input = (SidecarBridge, ScopeKey);
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test-install-tool-hooks"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        install_tool_hooks(&context, &config.0, config.1.clone()).await
    }
}

#[tokio::test]
async fn ut_tool_hooks_are_installed_before_any_plugin_extension() {
    let bridge = scoped_bridge(false, false).await;
    let authority = Arc::new(ToolAuthority::new());
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: NonZeroUsize::new(16).unwrap(),
        max_active: NonZeroUsize::new(8).unwrap(),
        max_marks: NonZeroUsize::new(4).unwrap(),
        max_query: NonZeroUsize::new(16).unwrap(),
        max_storage_bytes: NonZeroUsize::new(1024 * 1024).unwrap(),
    })
    .unwrap()
    .recorder();
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits::default(),
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let scope = authority.root_scope();

    // session-scoped 桥上还没有任何插件扩展：三类 hook 仍然必须安装成功。
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(InstallToolHooks, (bridge.clone(), scope)).unwrap())
        .await
        .unwrap();
    assert!(!bridge.listens_for_session(
        PERMISSION_EVENT,
        HookPhase::Decide,
        "s-1",
        HookAudience::PluginExtensions
    ));

    // 登记插件扩展后，已安装的 handler 按受众能看到它。
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("demo");
    std::fs::create_dir_all(root.join("extensions")).unwrap();
    let entry = root.join("extensions/a.ts");
    std::fs::write(&entry, "export {}\n").unwrap();
    let request = PluginLoadRequest {
        plugin_id: "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts".to_owned(),
        ecosystem: "codeagent".to_owned(),
        entry: entry.to_string_lossy().into_owned(),
        directory: root.to_string_lossy().into_owned(),
        worktree: root.to_string_lossy().into_owned(),
        scope: "user".to_owned(),
        source_digest: None,
        init: Default::default(),
        grants: vec![codeagent_compatibility_plugin_host_manager::HookGrant {
            grant_id: "plugin-extension-sdk".to_owned(),
            kind: codeagent_compatibility_plugin_host_manager::GrantKind::Sdk,
            session_ids: vec!["*".to_owned()],
            capabilities: Vec::new(),
        }],
    };
    let policy = codeagent_compatibility_plugin_host_manager::ExtensionPolicy {
        project: None,
        root: root.clone(),
    };
    bridge
        .register_plugin_extension(request, policy)
        .await
        .unwrap();
    bridge.record_session_cwd("s-1", &root);
    bridge.ensure_ready().await.unwrap();

    let listens = bridge.listens_for_session(
        PERMISSION_EVENT,
        HookPhase::Decide,
        "s-1",
        HookAudience::PluginExtensions,
    );
    assert!(
        listens,
        "插件扩展登记后，已安装的 permission.ask handler 必须能看到它"
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn ut_sidecar_apply_installs_session_activation_listeners() {
    let authority = Arc::new(ToolAuthority::new());
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: NonZeroUsize::new(16).unwrap(),
        max_active: NonZeroUsize::new(8).unwrap(),
        max_marks: NonZeroUsize::new(4).unwrap(),
        max_query: NonZeroUsize::new(16).unwrap(),
        max_storage_bytes: NonZeroUsize::new(1024 * 1024).unwrap(),
    })
    .unwrap()
    .recorder();
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits::default(),
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusPlugin,
                codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusConfig {
                    catalog: Default::default(),
                    options: Default::default(),
                    scopes: None,
                    output: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(
            codeagent_compatibility_plugin_host_manager::UnitProcessTransport::new("node", "unit"),
        ),
    );
    let sidecar = ExtensionSidecarConfig {
        bridge: bridge.clone(),
        scope: authority.root_scope(),
        workspace: Arc::from("workspace"),
        discovery: crate::DiscoverySources::new(std::env::temp_dir(), None),
        legacy_grants: None,
    };
    // 没有任何已登记插件时 session_opened 直接拒绝会话，先登记一个插件。
    bridge
        .register_plugin(PluginLoadRequest {
            plugin_id: "demo".to_owned(),
            ecosystem: "codeagent".to_owned(),
            entry: "demo.js".to_owned(),
            directory: "workspace".to_owned(),
            worktree: "workspace".to_owned(),
            scope: "user".to_owned(),
            source_digest: None,
            init: Default::default(),
            grants: Vec::new(),
        })
        .await
        .unwrap();
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(ExtensionSidecarPlugin, sidecar).unwrap())
        .await
        .unwrap();

    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let context = runtime.context();
    context
        .emit::<context_management_contracts::session::service::SessionCreatedEvent>(
            EventEnvelope::new(
                "00000000-0000-7000-8000-000000000000",
                "test",
                "1970-01-01T00:00:00.000Z",
                context_management_contracts::session::session::SessionCreatedPayload {
                    cwd: project.clone(),
                    params: std::collections::BTreeMap::new(),
                    parent_session_id: None,
                    parent_type: Default::default(),
                },
            )
            .with_session_id("s-1"),
        )
        .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while bridge.session_cwd("s-1").is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the sidecar must record the session cwd"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        bridge.is_session_open("s-1").await,
        "the sidecar must accept the session after SessionCreatedEvent"
    );
    fiber.dispose().await.unwrap();
}

/// 把插件管理服务发布到运行时的测试插件。
struct PublishManagement(Arc<plugin_management_contracts::PluginManagementService>);

impl Plugin for PublishManagement {
    type Config = Arc<plugin_management_contracts::PluginManagementService>;
    type Input = Arc<plugin_management_contracts::PluginManagementService>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test-publish-plugin-management"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _ = self;
        context
            .provide(Arc::clone(config))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

#[tokio::test]
async fn ut_sidecar_apply_registers_the_extension_service() {
    let authority = Arc::new(ToolAuthority::new());
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: NonZeroUsize::new(16).unwrap(),
        max_active: NonZeroUsize::new(8).unwrap(),
        max_marks: NonZeroUsize::new(4).unwrap(),
        max_query: NonZeroUsize::new(16).unwrap(),
        max_storage_bytes: NonZeroUsize::new(1024 * 1024).unwrap(),
    })
    .unwrap()
    .recorder();
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits::default(),
            tokio::runtime::Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusPlugin,
                codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusConfig {
                    catalog: Default::default(),
                    options: Default::default(),
                    scopes: None,
                    output: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config = codeagent_plugin_plugin_management::PluginConfig::new(
        directory.path().join("root"),
        &project,
    );
    let catalog = Arc::new(codeagent_plugin_plugin_management::PluginCatalog::new(
        config,
        None,
        codeagent_plugin_plugin_management::ComponentCatalogs::default(),
    ));
    let management = Arc::new(plugin_management_contracts::PluginManagementService::new(
        codeagent_plugin_plugin_management::SharedPluginCatalog(Arc::clone(&catalog)),
    ));
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(PublishManagement(Arc::clone(&management)), management)
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(catalog.last_extension_report().is_none());

    // sidecar 挂载：发布扩展服务并主动登记到插件管理。
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(
            codeagent_compatibility_plugin_host_manager::UnitProcessTransport::new("node", "unit"),
        ),
    );
    let sidecar = ExtensionSidecarConfig {
        bridge,
        scope: authority.root_scope(),
        workspace: Arc::from("workspace"),
        discovery: crate::DiscoverySources::new(std::env::temp_dir(), None),
        legacy_grants: None,
    };
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(ExtensionSidecarPlugin, sidecar).unwrap())
        .await
        .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while catalog.last_extension_report().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the sidecar must register the extension service"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        runtime
            .context()
            .reflect()
            .get::<plugin_management_contracts::PluginExtensionService>(
                cordis_plugin_sdk::ServiceVisibility::Published,
            )
            .unwrap()
            .is_some(),
        "the sidecar must publish the extension service"
    );
    fiber.dispose().await.unwrap();
}

#[test]
fn ut_invalid_tool_patch_logs_only_the_failure_class_and_preserves_output() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let writer = log.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.try_clone().unwrap())
        .finish();
    let outcomes: Vec<PluginOutcome> = serde_json::from_value(serde_json::json!([{
        "pluginId": "private-plugin",
        "outcome": "ok",
        "patch": [{"op": "replace", "path": "/private/argument", "value": "cat /private/input"}]
    }]))
    .unwrap();
    let mut view = serde_json::json!({"output": "https://private.example/?token=secret"});
    let original = view.clone();
    tracing::subscriber::with_default(subscriber, || {
        apply_plugin_patches(&mut view, "tools/call", HookPhase::After, &outcomes).unwrap();
    });
    assert_eq!(view, original);
    let logs = std::fs::read_to_string(log.path()).unwrap();
    assert!(logs.contains("extension patch was skipped"));
    assert!(logs.contains("invalid_patch"));
    assert!(!logs.contains("private"));
    assert!(!logs.contains("secret"));
}

#[test]
fn ut_tool_hook_diagnostics_reject_free_form_call_ids() {
    assert_eq!(diagnostic_id("call.1_A-b"), Some("call.1_A-b"));
    let limit = "a".repeat(128);
    assert_eq!(diagnostic_id(&limit), Some(limit.as_str()));
    assert_eq!(diagnostic_id(&limit.repeat(2)), None);
    for id in [
        "",
        "cat /private/input",
        r"C:\private\tool",
        "https://example.test/?token=x",
        "call\nforged",
    ] {
        assert_eq!(diagnostic_id(id), None);
    }
}
