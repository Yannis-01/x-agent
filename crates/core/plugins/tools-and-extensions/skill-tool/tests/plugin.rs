//! `Skill` 工具注册的行为。
//!
//! 只驱动 [`register`]：它接收一个真实的 `ToolRuntimeService`，后端是一个
//! 记录调用的最小 `ToolCatalog`。`ToolGateway` 的调用协议（prepare /
//! invoke / reject）由 Tool Runtime 自己负责，这里不会被触及，因此留作
//! `unimplemented!()`。

use codeagent_plugin_skill_tool::{SKILL_TOOL_NAME, SkillTool, Sources};
use observability_service_contracts::{
    ObservationError, OperationContext, OperationFact, OperationKind, OperationRecorder,
    OperationRecording, OperationStart, OperationToken,
};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolCatalog,
    ToolDefinition, ToolExecutionMode, ToolGateway, ToolInfo, ToolName, ToolPreparationFuture,
    ToolPreparedCall, ToolRawOutput, ToolRegistration, ToolRegistrationOptions, ToolRuntimeError,
    ToolRuntimeFuture, ToolRuntimeService, ToolSchemaQuery, ToolSchemaSnapshot,
};

/// 空的操作记录后端：注册测试不产生运行期操作，这里只满足构造签名。
struct NoRecording;

impl OperationRecording for NoRecording {
    fn begin(
        &self,
        _kind: OperationKind,
        _start: OperationStart,
    ) -> Result<OperationToken, ObservationError> {
        Err(ObservationError::Closed)
    }

    fn mark(
        &self,
        _context: &OperationContext,
        _fact: OperationFact,
    ) -> Result<(), ObservationError> {
        Err(ObservationError::Closed)
    }
}

fn recorder() -> OperationRecorder {
    OperationRecorder::from_shared(Arc::new(NoRecording))
}

/// 记录注册调用的最小后端。
#[derive(Default)]
struct RecordingBackend {
    registrations: Mutex<Vec<(ScopeKey, String, ToolDefinition)>>,
    next_generation: AtomicU64,
}

impl ToolCatalog for RecordingBackend {
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        _options: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let name = definition.name.as_str().to_owned();
        self.registrations
            .lock()
            .unwrap()
            .push((scope.clone(), name, definition));
        Ok(ToolRegistration::new(
            scope.clone(),
            ToolName::new(SKILL_TOOL_NAME).expect("SKILL_TOOL_NAME is a valid tool name"),
            generation,
        ))
    }

    fn unregister(&self, _registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        Ok(true)
    }

    fn schemas(&self, _query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        unimplemented!("not exercised by the registration tests")
    }

    fn lookup(
        &self,
        _name: &ToolName,
        _access: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        unimplemented!("not exercised by the registration tests")
    }
}

// Invocation belongs to the Tool Runtime; the registration tests never reach it.
impl ToolGateway for RecordingBackend {
    fn prepare<'a>(
        &'a self,
        _call: ToolCall,
        _context: ToolCallContext,
    ) -> ToolPreparationFuture<'a> {
        unimplemented!("invocation belongs to the Tool Runtime")
    }

    fn execution_mode(
        &self,
        _prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        unimplemented!("invocation belongs to the Tool Runtime")
    }

    fn invoke<'a>(
        &'a self,
        _prepared: ToolPreparedCall,
    ) -> ToolRuntimeFuture<'a, Arc<tool_execution_contracts::ToolInvocationResult>> {
        unimplemented!("invocation belongs to the Tool Runtime")
    }

    fn reject<'a>(
        &'a self,
        _call: ToolCall,
        _context: ToolCallContext,
        _error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<'a, Arc<tool_execution_contracts::ToolInvocationResult>> {
        unimplemented!("invocation belongs to the Tool Runtime")
    }
}

// Guard / drain plumbing belongs to the runtime; registration never reaches it.
impl tool_execution_contracts::ToolRuntimeBackend for RecordingBackend {
    fn drain_registration<'a>(
        &'a self,
        _registration: &'a ToolRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unimplemented!("drain belongs to the Tool Runtime")
    }
    fn register_guard(
        &self,
        _binding: tool_execution_contracts::ToolGuardBinding,
    ) -> Result<tool_execution_contracts::ToolGuardRegistration, ToolRuntimeError> {
        unimplemented!("guards belong to the Tool Runtime")
    }
    fn unregister_guard(
        &self,
        _registration: &tool_execution_contracts::ToolGuardRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unimplemented!("guards belong to the Tool Runtime")
    }
    fn register_after(
        &self,
        _binding: tool_execution_contracts::ToolAfterBinding,
    ) -> Result<tool_execution_contracts::ToolAfterRegistration, ToolRuntimeError> {
        unimplemented!("after hooks belong to the Tool Runtime")
    }
    fn unregister_after(
        &self,
        _registration: &tool_execution_contracts::ToolAfterRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unimplemented!("after hooks belong to the Tool Runtime")
    }
    fn drain_after<'a>(
        &'a self,
        _registration: &'a tool_execution_contracts::ToolAfterRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unimplemented!("drain belongs to the Tool Runtime")
    }
    fn register_rewrite(
        &self,
        _binding: tool_execution_contracts::ToolInputRewriteBinding,
    ) -> Result<tool_execution_contracts::ToolInputRewriteRegistration, ToolRuntimeError> {
        unimplemented!("rewrites belong to the Tool Runtime")
    }
    fn unregister_rewrite(
        &self,
        _registration: &tool_execution_contracts::ToolInputRewriteRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unimplemented!("rewrites belong to the Tool Runtime")
    }
    fn register_execution(
        &self,
        _binding: tool_execution_contracts::ToolExecutionBinding,
    ) -> Result<tool_execution_contracts::ToolExecutionRegistration, ToolRuntimeError> {
        unimplemented!("execution policies belong to the Tool Runtime")
    }
    fn unregister_execution(
        &self,
        _registration: &tool_execution_contracts::ToolExecutionRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unimplemented!("execution policies belong to the Tool Runtime")
    }
    fn drain_execution<'a>(
        &'a self,
        _registration: &'a tool_execution_contracts::ToolExecutionRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unimplemented!("drain belongs to the Tool Runtime")
    }
    fn register_ask(
        &self,
        _binding: tool_execution_contracts::ToolAskBinding,
    ) -> Result<tool_execution_contracts::ToolAskRegistration, ToolRuntimeError> {
        unimplemented!("ask policies belong to the Tool Runtime")
    }
    fn unregister_ask(
        &self,
        _registration: &tool_execution_contracts::ToolAskRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unimplemented!("ask policies belong to the Tool Runtime")
    }
    fn register_before(
        &self,
        _binding: tool_execution_contracts::ToolBeforeBinding,
    ) -> Result<tool_execution_contracts::ToolBeforeRegistration, ToolRuntimeError> {
        unimplemented!("before hooks belong to the Tool Runtime")
    }
    fn unregister_before(
        &self,
        _registration: &tool_execution_contracts::ToolBeforeRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unimplemented!("before hooks belong to the Tool Runtime")
    }
}

fn runtime() -> (ToolRuntimeService, Arc<RecordingBackend>, ToolAuthority) {
    let authority = ToolAuthority::new();
    let backend = Arc::new(RecordingBackend::default());
    let service =
        ToolRuntimeService::from_shared(authority.verifier(), backend.clone(), recorder());
    (service, backend, authority)
}

#[test]
fn registers_a_read_only_skill_tool_named_skill() {
    let (runtime, backend, authority) = runtime();
    let config = codeagent_plugin_skill_tool::SkillToolConfig::from_authority(&authority);
    codeagent_plugin_skill_tool::register(&runtime, &config, Sources::default()).unwrap();

    let regs = backend.registrations.lock().unwrap();
    assert_eq!(regs.len(), 1);
    let (scope, name, definition) = &regs[0];
    // The tool is registered on the host-issued root scope, not one the plugin made up.
    assert_eq!(scope, &authority.root_scope());
    assert_eq!(name, SKILL_TOOL_NAME);
    assert_eq!(
        definition.effect(),
        tool_execution_contracts::ToolEffect::ReadOnly
    );
    assert_eq!(definition.aliases, Vec::<ToolName>::new());
    assert_eq!(definition.input_schema["type"], "object");
    assert_eq!(
        definition.input_schema["required"],
        serde_json::json!(["name"])
    );
    assert!(
        definition
            .description
            .contains("Load a skill or prompt command by name")
    );
}

#[test]
fn the_description_does_not_depend_on_the_catalogues() {
    // Registered with full catalogues, the description is the same fixed text
    // as with none: nothing in it can go stale when the catalogues change.
    let (runtime, backend, authority) = runtime();
    let user = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(user.path().join("review")).unwrap();
    std::fs::write(
        user.path().join("review/SKILL.md"),
        "---\nname: review\ndescription: Review a change\n---\nBody.\n",
    )
    .unwrap();
    let skills = SkillCatalogService::new(
        codeagent_plugin_skill_management::SkillCatalog::load(
            &codeagent_plugin_skill_management::SkillConfig::new(user.path(), project.path()),
        )
        .unwrap(),
    );
    assert_eq!(skills.list().unwrap().len(), 1, "the fixture has a skill");
    let commands =
        CommandCatalogService::new(codeagent_plugin_command_management::CommandCatalog::new());
    let config = codeagent_plugin_skill_tool::SkillToolConfig::from_authority(&authority);
    codeagent_plugin_skill_tool::register(
        &runtime,
        &config,
        Sources {
            skills: Some(skills),
            commands: Some(commands),
            registry: None,
        },
    )
    .unwrap();
    let regs = backend.registrations.lock().unwrap();
    let description = &regs[0].2.description;
    assert_eq!(*description, codeagent_plugin_skill_tool::describe());
    assert!(
        !description.contains("review") && !description.contains("Review a change"),
        "the description must not list assets: {description}"
    );
}

#[test]
fn the_output_descriptor_turns_raw_output_into_a_text_result() {
    let tool = Arc::new(SkillTool::new(Sources::default()));
    let (_, description, schema) = tool.schema();
    let definition = codeagent_plugin_skill_tool::build_definition(
        SKILL_TOOL_NAME.to_owned(),
        description,
        schema,
        tool,
    )
    .unwrap();
    assert_eq!(
        definition.schema().name,
        ToolName::new(SKILL_TOOL_NAME).unwrap()
    );
    let descriptor = codeagent_plugin_skill_tool::output_descriptor();
    let raw = ToolRawOutput::new(serde_json::json!({ "content": "hello" }));
    let result = descriptor(&raw).unwrap();
    assert_eq!(result.content, "hello");
    assert!(!result.is_error);
}
