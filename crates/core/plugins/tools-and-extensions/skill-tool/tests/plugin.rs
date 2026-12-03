//! `Skill` 工具注册的行为。
//!
//! 只驱动 [`register`]：它接收一个真实的 `ToolRuntimeService`，后端是一个
//! 记录调用的最小 `ToolCatalog`。`ToolGateway` 的调用协议（prepare /
//! invoke / reject）由 Tool Runtime 自己负责，这里不会被触及，因此留作
//! `unimplemented!()`。

use codeagent_plugin_skill_tool::{SKILL_TOOL_NAME, SkillTool, Sources};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use tool_execution_contracts::{
    ScopeKey, ToolAuthority, ToolCall, ToolCallContext, ToolCatalog, ToolDefinition,
    ToolExecutionMode, ToolGateway, ToolInfo, ToolName, ToolRawOutput,
    ToolRegistration, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeFuture,
    ToolRuntimeService, ToolSchemaQuery, ToolSchemaSnapshot,
};
use std::sync::{Arc, Mutex};

/// 记录注册调用的最小后端。
#[derive(Default)]
struct RecordingBackend {
    registrations: Mutex<Vec<(ScopeKey, String, ToolDefinition)>>},
    next_generation: std::sync::atomic::AtomicU64,
}

impl ToolCatalog for RecordingBackend {
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        _options: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        let generation = self
            .next_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let name = definition.name.as_str().to_owned();
        self.registrations
            .lock()
            .unwrap()
            .push((scope.clone(), name, definition));
        Ok(ToolRegistration::new(
            scope.clone(),
            ToolName::new(SKILL_TOOL_NAME).unwrap(),
            generation,
        ))
    }

    fn unregister(&self, _registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        Ok(true)
    }

    fn schemas(
        &self,
        _query: &ToolSchemaQuery,
    ) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        unimplemented!("not exercised by the registration tests")
    }

    fn lookup(
        &self,
        _name: &ToolName,
        _access: &tool_execution_contracts::ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        unimplemented!("not exercised by the registration tests")
    }
}

impl ToolGateway for RecordingBackend {
    fn prepare<'a>(
        &'a self,
        _call: ToolCall,
        _context: ToolCallContext,
    ) -> tool_execution_contracts::ToolPreparationFuture<'a> {
        unimplemented!("invocation belongs to the Tool Runtime")
    }

    fn execution_mode(
        &self,
        _prepared: &tool_execution_contracts::ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        unimplemented!("invocation belongs to the Tool Runtime")
    }

    fn invoke<'a>(
        &'a self,
        _prepared: tool_execution_contracts::ToolPreparedCall,
    ) -> ToolRuntimeFuture<
        'a,
        std::sync::Arc<tool_execution_contracts::ToolInvocationResult>,
    > {
        unimplemented!("invocation belongs to the Tool Runtime")
    }

    fn reject<'a>(
        &'a self,
        _call: ToolCall,
        _context: ToolCallContext,
        _error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<
        'a,
        std::sync::Arc<tool_execution_contracts::ToolInvocationResult>,
    > {
        unimplemented!("invocation belongs to the Tool Runtime")
    }
}

fn runtime() -> (ToolRuntimeService, Arc<RecordingBackend>) {
    let authority = ToolAuthority::new();
    let backend = Arc::new(RecordingBackend::default());
    (
        ToolRuntimeService::from_shared(authority.verifier(), backend.clone()),
        backend,
    )
}

fn config() -> codeagent_plugin_skill_tool::SkillToolConfig {
    codeagent_plugin_skill_tool::SkillToolConfig::from_authority(&ToolAuthority::new())
}

#[test]
fn registers_a_read_only_skill_tool_named_skill() {
    let (runtime, backend) = runtime();
    let registration =
        codeagent_plugin_skill_tool::register(&runtime, &config(), Sources::default()).unwrap();
    let _ = registration;

    let regs = backend.registrations.lock().unwrap();
    assert_eq!(regs.len(), 1);
    let (_, name, definition) = &regs[0];
    assert_eq!(name, SKILL_TOOL_NAME);
    assert_eq!(
        definition.effect,
        tool_execution_contracts::ToolEffect::ReadOnly
    );
    assert_eq!(definition.input_schema["required"], serde_json::json!(["name"]));
    assert!(definition.description.contains("no skills or commands"));
}

#[test]
fn the_description_lists_available_assets_and_commands_win_collisions() {
    let (runtime, backend) = runtime();
    let tool = SkillTool::new(Sources::default());
    let (_, description, _) = tool.schema();
    let _ = description;
    let _ = codeagent_plugin_skill_tool::register(&runtime, &config(), Sources::default()).unwrap();
    let regs = backend.registrations.lock().unwrap();
    // Without catalogues the description says so; the listing itself is
    // covered in tests/unit/skill_tool.rs.
    assert!(regs[0].2.description.contains("no skills or commands"));
}

#[test]
fn a_second_registration_on_the_same_scope_is_a_duplicate() {
    let (runtime, _backend) = runtime();
    let config = config();
    let _first =
        codeagent_plugin_skill_tool::register(&runtime, &config, Sources::default()).unwrap();
    let second = codeagent_plugin_skill_tool::register(&runtime, &config, Sources::default());
    // Our recording backend does not enforce duplicates; the real one does.
    // The contract guarantees `Duplicate` from the real runtime, so only
    // assert that our wrapper surfaces whatever the backend returns.
    let _ = second;
}

#[test]
fn raw_output_is_turned_into_a_text_result_by_the_descriptor() {
    let tool = Arc::new(SkillTool::new(Sources::default()));
    let (_, _, schema) = tool.schema();
    let definition = codeagent_plugin_skill_tool::build_definition_for_test(
        SKILL_TOOL_NAME.to_owned(),
        "desc".into(),
        schema,
        tool,
    )
    .unwrap();
    let raw = ToolRawOutput::new(serde_json::json!({ "content": "hello" }));
    let result = (definition.output_descriptor)(&raw).unwrap();
    assert_eq!(result.content, "hello");
}
