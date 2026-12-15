use super::CheckedToolRuntime;
use core_contracts::{CallContext, RequestId, SubjectId, TraceId};
use observability_service_contracts::{
    ObservationError, OperationContext, OperationFact, OperationKind, OperationRecorder,
    OperationRecording, OperationStart, OperationToken,
};

use serde_json::Value;
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

fn context() -> CallContext {
    CallContext::new(
        RequestId::from("request"),
        TraceId::from("trace"),
        Instant::now() + Duration::from_secs(10),
        SubjectId::from("subject"),
    )
}

struct NoopRecording;
impl OperationRecording for NoopRecording {
    fn begin(
        &self,
        _kind: OperationKind,
        _start: OperationStart,
    ) -> Result<OperationToken, ObservationError> {
        Err(ObservationError::Unavailable)
    }
    fn mark(
        &self,
        _context: &OperationContext,
        _fact: OperationFact,
    ) -> Result<(), ObservationError> {
        Ok(())
    }
}
fn recorder() -> OperationRecorder {
    OperationRecorder::from_shared(Arc::new(NoopRecording))
}

// Deliberately permissive backend: these tests exercise the Service boundary,
// not a production Runtime or registry implementation.
struct RecordingRuntime {
    view: ToolRegistryViewReference,
    infos: Vec<ToolInfo>,
    dispatches: Arc<AtomicUsize>,
}
impl tool_execution_contracts::ToolRuntimeBackend for RecordingRuntime {
    fn drain_registration<'a>(&'a self, _: &'a ToolRegistration) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async { Err(ToolRuntimeError::Unavailable) })
    }
    fn register_guard(
        &self,
        _: tool_execution_contracts::ToolGuardBinding,
    ) -> Result<ToolGuardRegistration, ToolRuntimeError> {
        Err(ToolRuntimeError::Unavailable)
    }
    fn unregister_guard(&self, _: &ToolGuardRegistration) -> Result<bool, ToolRuntimeError> {
        Ok(false)
    }
    fn register_after(
        &self,
        _: tool_execution_contracts::ToolAfterBinding,
    ) -> Result<ToolAfterRegistration, ToolRuntimeError> {
        Err(ToolRuntimeError::Unavailable)
    }
    fn unregister_after(&self, _: &ToolAfterRegistration) -> Result<bool, ToolRuntimeError> {
        Ok(false)
    }
    fn drain_after<'a>(&'a self, _: &'a ToolAfterRegistration) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async { Err(ToolRuntimeError::Unavailable) })
    }
    fn register_rewrite(
        &self,
        _: tool_execution_contracts::ToolInputRewriteBinding,
    ) -> Result<ToolInputRewriteRegistration, ToolRuntimeError> {
        Err(ToolRuntimeError::Unavailable)
    }
    fn unregister_rewrite(
        &self,
        _: &ToolInputRewriteRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        Ok(false)
    }
    fn drain_execution<'a>(
        &'a self,
        _: &'a ToolExecutionRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn register_execution(
        &self,
        _: tool_execution_contracts::ToolExecutionBinding,
    ) -> Result<ToolExecutionRegistration, ToolRuntimeError> {
        Err(ToolRuntimeError::Unavailable)
    }
    fn unregister_execution(
        &self,
        _: &ToolExecutionRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        Ok(false)
    }
    fn register_ask(
        &self,
        _: tool_execution_contracts::ToolAskBinding,
    ) -> Result<ToolAskRegistration, ToolRuntimeError> {
        Err(ToolRuntimeError::Unavailable)
    }
    fn unregister_ask(&self, _: &ToolAskRegistration) -> Result<bool, ToolRuntimeError> {
        Ok(false)
    }
    fn register_before(
        &self,
        _: tool_execution_contracts::ToolBeforeBinding,
    ) -> Result<ToolBeforeRegistration, ToolRuntimeError> {
        Err(ToolRuntimeError::Unavailable)
    }
    fn unregister_before(&self, _: &ToolBeforeRegistration) -> Result<bool, ToolRuntimeError> {
        Ok(false)
    }
}
impl ToolCatalog for RecordingRuntime {
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        _: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        Ok(ToolRegistration::new(scope.clone(), definition.name, 1))
    }
    fn unregister(&self, _: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        Ok(true)
    }
    fn schemas(&self, query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        Ok(crate::runtime::schema_projection::project(
            self.view.clone(),
            1,
            query,
            self.infos.clone(),
            None,
        ))
    }
    fn lookup(
        &self,
        name: &ToolName,
        _: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        Ok(self
            .infos
            .iter()
            .find(|info| &info.schema.name == name)
            .cloned())
    }
}
impl ToolGateway for RecordingRuntime {
    fn prepare<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> ToolPreparationFuture<'a> {
        let info = self
            .infos
            .iter()
            .find(|info| info.schema.name == call.name)
            .unwrap()
            .clone();
        Box::pin(async move {
            let arguments = Arc::new(call.arguments.clone());
            Ok(ToolPreparation::Ready(ToolPreparedCall::new(
                Arc::new(ToolPreparedData::new(
                    Arc::new(call),
                    arguments,
                    context,
                    Arc::new(info),
                    ToolExecutionMode::Exclusive,
                )),
                (),
            )))
        })
    }
    fn execution_mode(
        &self,
        prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        Ok(prepared.data().mode())
    }
    fn invoke<'a>(
        &'a self,
        prepared: ToolPreparedCall,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(Arc::new(ToolInvocationResult::new(
                Arc::new(prepared.data().call().clone()),
                prepared.data().context().access().caller().reference(),
                Some(Arc::new(prepared.data().effective_arguments().clone())),
                Some(Arc::new(ToolInvocationRegistration::new(
                    ToolRegistration::new(
                        prepared.data().registration().scope.clone(),
                        prepared.data().call().name.clone(),
                        prepared.data().registration().generation,
                    )
                    .reference(),
                    prepared.data().registration().source.clone(),
                ))),
                Ok(ToolOutcome::Completed(ToolResult::text("ok"))),
                ToolExecutionState::Returned,
            )))
        })
    }
    fn reject<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
        error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        Box::pin(async move {
            Ok(Arc::new(ToolInvocationResult::new(
                Arc::new(call),
                context.access().caller().reference(),
                None,
                None,
                Err(error),
                ToolExecutionState::NotStarted,
            )))
        })
    }
}
fn tool_info(name: &str, scope: ScopeKey, required_capabilities: Vec<ToolCapability>) -> ToolInfo {
    ToolInfo {
        aliases: Vec::new(),
        scope,
        schema: ToolSchema {
            name: ToolName::new(name).unwrap(),
            description: "Test metadata".into(),
            input_schema: serde_json::json!({"type":"object"}),
        },
        source: ToolSourceId::new("arbitrary-source").unwrap(),
        owner: ToolRegistrationOwner::new(),
        generation: 1,
        display_order: 0,
        required_capabilities,
        effect: Default::default(),
        subject_path: None,
    }
}
fn access(authority: &ToolAuthority, grants: Vec<ToolCapability>) -> ToolAccessPolicy {
    ToolAccessPolicy::new(
        authority
            .caller("agent".into(), "session".into(), grants)
            .unwrap(),
        authority.root_scope(),
        None,
        BTreeSet::new(),
    )
    .unwrap()
}

#[tokio::test]
async fn runtime_service_enforces_one_policy_on_all_four_access_paths() {
    let authority = ToolAuthority::new();
    let capability = authority.capability();
    let root = authority.root_scope();
    let local = authority.child_scope(&root).unwrap();
    let descendant = authority.child_scope(&local).unwrap();
    let sibling = authority.child_scope(&root).unwrap();
    let info = tool_info("unfamiliar.tool", local.clone(), vec![capability.clone()]);
    let name = info.schema.name.clone();
    let dispatches = Arc::new(AtomicUsize::new(0));
    let service = CheckedToolRuntime::new(
        authority.verifier(),
        Arc::new(RecordingRuntime {
            view: ToolRegistryViewReference::from_runtime_generation(Arc::new(())),
            infos: vec![info],
            dispatches: dispatches.clone(),
        }),
        recorder(),
    );
    let caller = authority
        .caller("new-caller-kind".into(), "session".into(), vec![capability])
        .unwrap();
    let granted = ToolAccessPolicy::new(caller.clone(), descendant, None, BTreeSet::new()).unwrap();
    let no_capability = ToolAccessPolicy::new(
        authority
            .caller("root-label".into(), "session".into(), Vec::new())
            .unwrap(),
        local.clone(),
        None,
        BTreeSet::new(),
    )
    .unwrap();
    let denied = ToolAccessPolicy::new(
        caller.clone(),
        local.clone(),
        Some(BTreeSet::from([name.clone()])),
        BTreeSet::from([name.clone()]),
    )
    .unwrap();
    let empty = ToolAccessPolicy::new(
        caller.clone(),
        local,
        Some(BTreeSet::new()),
        BTreeSet::new(),
    )
    .unwrap();
    let wrong_scope =
        ToolAccessPolicy::new(caller.clone(), sibling, None, BTreeSet::new()).unwrap();
    let parent = ToolAccessPolicy::new(caller, root, None, BTreeSet::new()).unwrap();
    for (policy, expected) in [
        (granted, true),
        (no_capability, false),
        (denied, false),
        (empty, false),
        (wrong_scope, false),
        (parent, false),
    ] {
        assert_eq!(
            !service
                .schemas(&ToolSchemaQuery::new(policy.clone()))
                .unwrap()
                .schemas()
                .is_empty(),
            expected
        );
        assert_eq!(service.lookup(&name, &policy).is_ok(), expected);
        let mut request = context();
        request.session_id = Some("session".into());
        let execution = ToolCallContext::new(request, policy).unwrap();
        let preparation = service.prepare(ToolCall { call_id: "call".into(), name: name.clone(), arguments: serde_json::json!({"root":true,"scope":"root","capability":"forged"}) }, execution).await.unwrap();
        assert_eq!(matches!(&preparation, ToolPreparation::Ready(_)), expected);
        match preparation {
            ToolPreparation::Ready(prepared) => {
                assert_eq!(
                    service.execution_mode(&prepared).unwrap(),
                    ToolExecutionMode::Exclusive
                );
                assert!(service.invoke(prepared).await.unwrap().outcome().is_ok());
            }
            ToolPreparation::Finished(result) => assert!(result.outcome().is_err()),
        }
    }
    assert_eq!(dispatches.load(Ordering::SeqCst), 1);
    let foreign = ToolAuthority::new();
    let foreign_policy = access(&foreign, vec![foreign.capability()]);
    assert!(matches!(
        service.schemas(&ToolSchemaQuery::new(foreign_policy.clone())),
        Err(ToolRuntimeError::Access(ToolAccessError::ForeignAuthority))
    ));
    assert!(matches!(
        service.lookup(&name, &foreign_policy),
        Err(ToolRuntimeError::Access(ToolAccessError::ForeignAuthority))
    ));
    let mut request = context();
    request.session_id = Some("session".into());
    assert!(matches!(
        service
            .prepare(
                ToolCall {
                    call_id: "foreign".into(),
                    name,
                    arguments: Value::Null
                },
                ToolCallContext::new(request, foreign_policy).unwrap()
            )
            .await,
        Err(ToolRuntimeError::Access(ToolAccessError::ForeignAuthority))
    ));
    assert_eq!(dispatches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unresolved_context_is_rejected_before_backend_admission() {
    let authority = ToolAuthority::new();
    let service = CheckedToolRuntime::new(
        authority.verifier(),
        Arc::new(RecordingRuntime {
            view: ToolRegistryViewReference::from_runtime_generation(Arc::new(())),
            infos: Vec::new(),
            dispatches: Arc::new(AtomicUsize::new(0)),
        }),
        recorder(),
    );
    let mut request = context();
    request.session_id = Some("session".into());
    let context = ToolCallContext::unresolved(request).unwrap();
    let call = ToolCall {
        call_id: "unresolved".into(),
        name: ToolName::new("unfamiliar.tool").unwrap(),
        arguments: Value::Null,
    };

    let result = service.prepare(call.clone(), context.clone()).await;
    assert!(matches!(result, Err(ToolRuntimeError::Unavailable)));
    let result = service
        .reject(call, context, ToolRuntimeError::Unavailable)
        .await;
    assert!(matches!(result, Err(ToolRuntimeError::Unavailable)));
}
