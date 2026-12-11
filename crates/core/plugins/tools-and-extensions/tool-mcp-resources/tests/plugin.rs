//! Registration behaviour of the MCP resource tools.
//!
//! The tests drive [`register`] against a real `ToolRuntimeService` whose
//! backend only records registrations. Invocation belongs to the Tool Runtime
//! and is not exercised here.

use codeagent_plugin_tool_mcp_resources::{
    LIST_MCP_RESOURCES_TOOL_NAME, McpResourcesConfig, READ_MCP_RESOURCE_TOOL_NAME,
    REFRESH_MCP_TOOLS_TOOL_NAME,
};
use mcp_contracts::{
    McpAddOutcome, McpAddRequest, McpBackend, McpError, McpFuture, McpReadResult, McpRemovedServer,
    McpScope, McpServerStatus, McpService, McpToolInfo, McpToolResult,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolCatalog,
    ToolDefinition, ToolExecutionMode, ToolGateway, ToolInfo, ToolName, ToolPreparationFuture,
    ToolPreparedCall, ToolRegistration, ToolRegistrationOptions, ToolRuntimeError,
    ToolRuntimeFuture, ToolRuntimeService, ToolSchemaQuery, ToolSchemaSnapshot,
};

#[derive(Default)]
struct RecordingBackend {
    registrations: Mutex<Vec<(ScopeKey, String, ToolDefinition)>>,
    unregistered: Mutex<Vec<String>>,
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
            .push((scope.clone(), name.clone(), definition));
        Ok(ToolRegistration::new(
            scope.clone(),
            ToolName::new(&name).expect("registered names are valid"),
            generation,
        ))
    }

    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        self.unregistered
            .lock()
            .unwrap()
            .push(registration.name().as_str().to_owned());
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

struct NoMcp;

impl McpBackend for NoMcp {
    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn add(&self, _request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        unimplemented!("no MCP service is present")
    }
    fn remove(&self, _name: &str, _scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        unimplemented!("no MCP service is present")
    }
    fn connect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("no MCP service is present")
    }
    fn disconnect(&self, _name: &str) -> McpFuture<'_, McpServerStatus> {
        unimplemented!("no MCP service is present")
    }
    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        unimplemented!("no MCP service is present")
    }
    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn list_resources(&self, _server: &str) -> McpFuture<'_, Vec<mcp_contracts::McpResourceInfo>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn read_resource(&self, _server: &str, _uri: &str) -> McpFuture<'_, McpReadResult> {
        Box::pin(async move { Err(McpError::Unavailable("no MCP service".to_owned())) })
    }
    fn call_tool(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: serde_json::Value,
    ) -> McpFuture<'_, McpToolResult> {
        unimplemented!("no MCP service is present")
    }
    fn refresh_tools(&self, _server: &str) -> McpFuture<'_, Vec<McpToolInfo>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
    fn elicitations(&self) -> McpFuture<'_, Vec<mcp_contracts::McpElicitation>> {
        unimplemented!("no MCP service is present")
    }
    fn reply_elicitation(
        &self,
        _server: &str,
        _elicitation_id: Option<&str>,
        _action: mcp_contracts::ElicitationAction,
        _content: Option<serde_json::Value>,
    ) -> McpFuture<'_, ()> {
        unimplemented!("no MCP service is present")
    }
}

fn runtime() -> (ToolRuntimeService, Arc<RecordingBackend>, ToolAuthority) {
    let authority = ToolAuthority::new();
    let backend = Arc::new(RecordingBackend::default());
    let service = ToolRuntimeService::new(backend.clone());
    (service, backend, authority)
}

fn config(authority: &ToolAuthority) -> McpResourcesConfig {
    McpResourcesConfig::new(
        authority.root_scope(),
        ToolRegistrationOptions::new(
            tool_execution_contracts::ToolRegistrationOwner::new(),
            tool_execution_contracts::ToolSourceId::new("codeagent/tool/mcp-resources")
                .expect("valid tool source"),
        ),
    )
}

#[test]
fn registers_all_three_tools_on_the_host_scope() {
    let (runtime, backend, authority) = runtime();
    let owned = codeagent_plugin_tool_mcp_resources::register(
        &runtime,
        &config(&authority),
        McpService::new(NoMcp),
    )
    .unwrap();
    assert_eq!(owned.len(), 3);

    let registrations = backend.registrations.lock().unwrap();
    assert_eq!(registrations.len(), 3);
    let names: Vec<_> = registrations
        .iter()
        .map(|(_, name, _)| name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            LIST_MCP_RESOURCES_TOOL_NAME,
            READ_MCP_RESOURCE_TOOL_NAME,
            REFRESH_MCP_TOOLS_TOOL_NAME
        ]
    );
    for (scope, _, _) in registrations.iter() {
        assert_eq!(scope, &authority.root_scope());
    }
    assert!(
        registrations
            .iter()
            .all(|(_, _, definition)| definition.effect()
                == tool_execution_contracts::ToolEffect::ReadOnly)
    );
}

#[test]
fn dropping_the_receipts_unregisters_every_tool() {
    let (runtime, backend, authority) = runtime();
    let owned = codeagent_plugin_tool_mcp_resources::register(
        &runtime,
        &config(&authority),
        McpService::new(NoMcp),
    )
    .unwrap();
    drop(owned);
    let unregistered = backend.unregistered.lock().unwrap();
    assert_eq!(unregistered.len(), 3);
}
