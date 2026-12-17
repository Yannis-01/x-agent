//! Closed operation facts. Observation refusal never changes Runtime behavior.
use observability_service_contracts::OperationRecorder;
use observability_service_contracts::{
    ObservationError, OperationCompletion, OperationContext, OperationErrorClass,
    OperationExecutionState, OperationFact, OperationKind, OperationOutcome, OperationReference,
    OperationRootReason, OperationStart, OperationToken, RecordedDecision,
    RecordedNotificationOutcome, RecordedNotificationRejection, RuntimeNotificationKind,
    RuntimeOperationStage,
};
use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Mutex,
};
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ToolExecutionState, ToolGuardDecision, ToolInvocationResult,
    ToolOutcome, ToolPolicyId, ToolRuntimeError,
};

#[derive(Clone)]
pub(crate) struct Diagnostics {
    pub(crate) recorder: OperationRecorder,
}
impl Diagnostics {
    pub(super) fn new(recorder: OperationRecorder) -> Self {
        Self { recorder }
    }
    pub(super) fn root(&self, kind: OperationKind) -> Span {
        self.start(
            kind,
            OperationStart::Root {
                reason: OperationRootReason::RuntimeLifecycle,
                link: None,
            },
        )
    }
    pub(super) fn call(&self) -> Span {
        self.start(
            OperationKind::ToolCall,
            OperationStart::Root {
                reason: OperationRootReason::MissingParentContext,
                link: None,
            },
        )
    }
    pub(super) fn notification(
        &self,
        kind: RuntimeNotificationKind,
        link: Option<OperationReference>,
    ) -> Span {
        self.start(
            OperationKind::Notification(kind),
            OperationStart::Root {
                reason: if link.is_some() {
                    OperationRootReason::FollowsCompletedOperation
                } else {
                    OperationRootReason::RuntimeLifecycle
                },
                link,
            },
        )
    }
    fn begin(
        &self,
        kind: OperationKind,
        start: OperationStart,
    ) -> Result<OperationToken, ObservationError> {
        catch_unwind(AssertUnwindSafe(|| self.recorder.begin(kind, start)))
            .unwrap_or(Err(ObservationError::Unavailable))
    }

    fn start(&self, kind: OperationKind, start: OperationStart) -> Span {
        self.span(self.begin(kind, start).ok())
    }
    fn span(&self, token: Option<OperationToken>) -> Span {
        let context = token.as_ref().map(OperationToken::context);
        Span {
            diagnostics: self.clone(),
            context,
            token: Mutex::new(token),
        }
    }
}
pub(super) struct Span {
    diagnostics: Diagnostics,
    context: Option<OperationContext>,
    token: Mutex<Option<OperationToken>>,
}
impl Span {
    pub(super) fn reference(&self) -> Option<OperationReference> {
        self.context.as_ref().map(OperationContext::reference)
    }
    pub(super) fn child(&self, stage: RuntimeOperationStage) -> Self {
        self.nested(OperationKind::ToolStage(stage))
    }
    fn nested(&self, kind: OperationKind) -> Self {
        match &self.context {
            Some(context) => self
                .diagnostics
                .start(kind, OperationStart::Child(context.clone())),
            None => self.diagnostics.start(
                kind,
                OperationStart::Root {
                    reason: OperationRootReason::MissingParentContext,
                    link: None,
                },
            ),
        }
    }
    pub(super) fn notice(&self, kind: RuntimeNotificationKind, follows: bool) -> Self {
        let Some(context) = &self.context else {
            return self.diagnostics.start(
                OperationKind::Notification(kind),
                OperationStart::Root {
                    reason: OperationRootReason::MissingParentContext,
                    link: None,
                },
            );
        };
        if follows {
            return self
                .diagnostics
                .notification(kind, Some(context.reference()));
        }
        let token = self.diagnostics.begin(
            OperationKind::Notification(kind),
            OperationStart::Child(context.clone()),
        );
        match token {
            Err(ObservationError::ParentClosed | ObservationError::NotRetained) => self
                .diagnostics
                .notification(kind, Some(context.reference())),
            result => self.diagnostics.span(result.ok()),
        }
    }
    pub(super) fn rejected(&self, cause: RecordedNotificationRejection) {
        self.fact(OperationFact::NotificationRejected(cause));
        self.fact(OperationFact::Notification(
            if cause == RecordedNotificationRejection::Capacity {
                RecordedNotificationOutcome::Capacity
            } else {
                RecordedNotificationOutcome::Failed
            },
        ));
        self.outcome(OperationOutcome::Error(OperationErrorClass::Unavailable));
    }

    pub(super) fn fact(&self, fact: OperationFact) {
        if let Some(context) = &self.context {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                self.diagnostics.recorder.mark(context, fact)
            }));
        }
    }
    pub(super) fn complete(&self, completion: OperationCompletion) {
        let token = self.token.lock().ok().and_then(|mut token| token.take());
        if let Some(token) = token {
            let _ = catch_unwind(AssertUnwindSafe(|| token.end(completion)));
        }
    }
    pub(super) fn outcome(&self, outcome: OperationOutcome) {
        self.complete(OperationCompletion::new(outcome));
    }
    pub(super) fn result<T>(
        self,
        result: Result<T, ToolRuntimeError>,
    ) -> Result<T, ToolRuntimeError> {
        self.outcome(
            result
                .as_ref()
                .map_or_else(error_outcome, |_| OperationOutcome::Success),
        );
        result
    }
    pub(super) fn sync<T>(
        &self,
        stage: RuntimeOperationStage,
        action: impl FnOnce() -> Result<T, ToolRuntimeError>,
    ) -> Result<T, ToolRuntimeError> {
        let span = self.child(stage);
        span.result(action())
    }
    pub(super) async fn observe<T>(
        &self,
        stage: RuntimeOperationStage,
        action: impl Future<Output = Result<T, ToolRuntimeError>>,
    ) -> Result<T, ToolRuntimeError> {
        let span = self.child(stage);
        span.result(action.await)
    }
    pub(super) async fn decision<T>(
        &self,
        stage: RuntimeOperationStage,
        action: impl Future<Output = Result<T, ToolRuntimeError>>,
        classify: impl FnOnce(&T) -> (RecordedDecision, OperationOutcome),
    ) -> Result<T, ToolRuntimeError> {
        let span = self.child(stage);
        let result = action.await;
        match &result {
            Ok(value) => {
                let (decision, outcome) = classify(value);
                span.fact(OperationFact::Decision(decision));
                span.outcome(outcome);
            }
            Err(error) => span.outcome(error_outcome(error)),
        }
        result
    }
    pub(super) fn invocation(&self, result: &ToolInvocationResult) {
        let outcome = match result.outcome() {
            Ok(ToolOutcome::Completed(value)) if value.is_error => OperationOutcome::BusinessError,
            Ok(ToolOutcome::Completed(_)) => OperationOutcome::Success,
            Ok(ToolOutcome::Denied { .. }) => OperationOutcome::Denied,
            Ok(ToolOutcome::Deferred { .. }) => OperationOutcome::Abandoned,
            Err(error) => error_outcome(error),
        };
        let execution = match result.execution() {
            ToolExecutionState::NotStarted => OperationExecutionState::NotStarted,
            ToolExecutionState::Returned => OperationExecutionState::Returned,
            ToolExecutionState::Unknown => OperationExecutionState::Unknown,
        };
        self.complete(OperationCompletion::new(outcome).with_execution(execution));
    }
}
pub(super) fn error_outcome(error: &ToolRuntimeError) -> OperationOutcome {
    use observability_service_contracts::OperationErrorClass as Class;
    use tool_execution_contracts::{ToolAccessError as Access, ToolRuntimeError as Error};

    OperationOutcome::Error(match error {
        Error::Cancelled => return OperationOutcome::Cancelled,
        Error::Timeout => return OperationOutcome::Timeout,
        Error::Access(error) => match error {
            Access::ForeignAuthority => Class::ForeignAuthority,
            Access::InvalidIdentity => Class::InvalidIdentity,
            Access::MissingCapability => Class::MissingCapability,
            Access::SessionMismatch => Class::SessionMismatch,
        },
        Error::InvalidDefinition { .. } => Class::InvalidDefinition,
        Error::Duplicate { .. } => Class::Conflict,
        Error::NotFound { .. } => Class::NotFound,
        Error::NotVisible { .. } => Class::NotVisible,
        Error::InvalidInput { .. } => Class::InvalidInput,
        Error::Execution { .. } => Class::Execution,
        Error::Unavailable => Class::Unavailable,
        Error::InvalidPreparation => Class::InvalidPreparation,
        Error::StaleRegistration { .. } => Class::StaleRegistration,
        Error::RecursiveWait => Class::RecursiveWait,
    })
}
pub(super) fn before_decision(
    value: &(
        PreToolDecision,
        Vec<ToolPolicyId>,
        Vec<cordis_plugin_sdk::GenerationCancellation>,
    ),
) -> (RecordedDecision, OperationOutcome) {
    before_decision_only(&value.0)
}
pub(super) fn before_decision_only(
    value: &PreToolDecision,
) -> (RecordedDecision, OperationOutcome) {
    match value {
        PreToolDecision::Allow => (RecordedDecision::Allow, OperationOutcome::Success),
        PreToolDecision::Ask { .. } => (RecordedDecision::Ask, OperationOutcome::Success),
        PreToolDecision::Deny { .. } => (RecordedDecision::Deny, OperationOutcome::Denied),
        PreToolDecision::Deferred { .. } => {
            (RecordedDecision::Deferred, OperationOutcome::Abandoned)
        }
    }
}
pub(super) fn ask_decision(value: &AskResolution) -> (RecordedDecision, OperationOutcome) {
    match value {
        AskResolution::Allow => (RecordedDecision::Allow, OperationOutcome::Success),
        AskResolution::Rejected { .. } => (RecordedDecision::Rejected, OperationOutcome::Denied),
        AskResolution::Cancelled => (RecordedDecision::Cancelled, OperationOutcome::Cancelled),
        AskResolution::Unavailable => (
            RecordedDecision::Unavailable,
            OperationOutcome::Error(OperationErrorClass::Unavailable),
        ),
    }
}
pub(super) fn guard_decision(value: &ToolGuardDecision) -> (RecordedDecision, OperationOutcome) {
    match value {
        ToolGuardDecision::Allow => (RecordedDecision::Allow, OperationOutcome::Success),
        ToolGuardDecision::Deny { .. } => (RecordedDecision::Deny, OperationOutcome::Denied),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/diagnostics.rs"]
mod tests;
