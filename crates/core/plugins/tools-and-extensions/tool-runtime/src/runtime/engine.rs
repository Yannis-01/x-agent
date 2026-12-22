use super::{
    LocalToolRegistry,
    observation::CallTrace,
    owner::{HostInner, NotificationPermit, in_call_owner},
    schema::{InputSchema, within_depth},
};
use cordis_plugin_sdk::{Context, DispatchMode, Event, EventRouting, GenerationCancellation};
use core_contracts::*;
use futures_util::FutureExt;
use observability_service_contracts::{
    OperationCompletion, OperationErrorClass, OperationExecutionState, OperationFact,
    OperationKind, OperationOutcome, OperationReference, QueryOperation, RecordedDecision,
    RecordedNotificationOutcome, RecordedNotificationPhase, RecordedNotificationRejection,
    RegistryOperation, RuntimeNotificationKind, RuntimeOperationStage,
};
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Instant,
};
use tokio::sync::{oneshot, watch};
use tool_execution_contracts::*;
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ScopeKey, ToolAccessPolicy, ToolAfterRegistration,
    ToolAskInput, ToolAskRegistration, ToolBeforeRegistration, ToolBodyOutput, ToolCall,
    ToolCallContext, ToolCallOrigin, ToolCancellationView, ToolCatalog, ToolDefinition,
    ToolExecutionFailure, ToolExecutionFeedback, ToolExecutionMode, ToolExecutionRegistration,
    ToolExecutionReport, ToolExecutionState, ToolGateway, ToolGuardDecision, ToolGuardRegistration,
    ToolInfo, ToolInputRewriteInput, ToolInputRewriteRegistration, ToolInputRewriteReport,
    ToolInvocationReference, ToolInvocationRegistration, ToolInvocationResult, ToolName,
    ToolOutcome, ToolPolicyInput, ToolPreparation, ToolPreparationFuture, ToolPreparedCall,
    ToolPreparedData, ToolProgress, ToolRegistration, ToolRegistrationOptions,
    ToolRegistryViewChange, ToolRuntimeError, ToolRuntimeFuture, ToolSchemaQuery,
    ToolSchemaSnapshot,
};
use tool_execution_contracts::{
    ToolFailureEvent, ToolFailureNotice, ToolProgressEvent, ToolProgressNotice,
    ToolRegistryChangedEvent, ToolRegistryChangedNotice, ToolResultEvent, ToolResultNotice,
    ToolRunningEvent, ToolRunningNotice,
};
mod approval;
pub(crate) mod execution;

pub(crate) struct RuntimeEngine {
    pub(super) host: Arc<HostInner>,
    registry: LocalToolRegistry,
    pub(super) generation: Arc<()>,
    pub(super) cancellation: GenerationCancellation,
    pub(super) context: Context,
    myself: Weak<Self>,
    notification_closed: AtomicBool,
}
impl RuntimeEngine {
    pub(crate) fn new(
        host: Arc<HostInner>,
        cancellation: GenerationCancellation,
        context: Context,
    ) -> Arc<Self> {
        let generation = Arc::new(());
        Arc::new_cyclic(|myself: &Weak<Self>| {
            let observing = myself.clone();
            Self {
                registry: LocalToolRegistry::new(
                    host.authority.clone(),
                    host.diagnostics.recorder.clone(),
                )
                .with_notifications(
                    generation.clone(),
                    Arc::new(move |notice, link| {
                        if let Some(engine) = observing.upgrade() {
                            engine.registry_changed(notice, link);
                        }
                    }),
                ),
                host,
                generation: generation.clone(),
                cancellation,
                context,
                myself: myself.clone(),
                notification_closed: AtomicBool::new(false),
            }
        })
    }
    fn require_active(&self) -> Result<(), ToolRuntimeError> {
        if self.cancellation.is_cancelled() || self.host.is_closed() {
            Err(ToolRuntimeError::Unavailable)
        } else {
            Ok(())
        }
    }
    fn check_catalog_active(&self, kind: OperationKind) -> Result<(), ToolRuntimeError> {
        let result = self.require_active();
        if let Err(error) = &result {
            self.host
                .diagnostics
                .root(kind)
                .outcome(super::diagnostics::error_outcome(error));
        }
        result
    }
    pub(crate) async fn retire(&self) -> Result<(), ToolRuntimeError> {
        // Seal regular registry notices before closure. The enqueue checks this
        // flag under the same Host lock used by drain, so a delayed publisher
        // cannot create a new owner after the generation was reported drained.
        self.notification_closed.store(true, Ordering::Release);
        self.registry.retire()?;
        self.host.drain_generation(&self.generation).await
    }
    fn notification<E: Event<Output = ()>>(
        &self,
        args: E::Args,
        permit: NotificationPermit,
        observation: super::diagnostics::Span,
        phase: RecordedNotificationPhase,
    ) -> NotificationTail {
        observation.fact(OperationFact::NotificationPhase(phase));
        self.host.snapshot_into(&observation);
        let context = self.context.clone();
        let outcome = Arc::new(Mutex::new(RecordedNotificationOutcome::Cancelled));
        let recorded = outcome.clone();
        let attempt = async move {
            let result = AssertUnwindSafe(async {
                context
                    .with_event_routing(EventRouting::TargetAndAncestors(
                        context.event_scope().clone(),
                    ))
                    .events()
                    .dispatch::<E>(DispatchMode::Parallel, args)?
                    .parallel()
                    .await
            })
            .catch_unwind()
            .await;
            let result = match result {
                Ok(Ok(())) => RecordedNotificationOutcome::Delivered,
                Ok(Err(_)) => RecordedNotificationOutcome::Failed,
                Err(_) => RecordedNotificationOutcome::Panicked,
            };
            if let Ok(mut value) = recorded.lock() {
                *value = result;
            }
        };
        NotificationTail {
            future: Some(Box::pin(
                agent_telemetry::Scope::current()
                    .during(agent_observation::inherit_context(attempt)),
            )),
            permit: Some(permit),
            observation,
            outcome,
            settled: false,
        }
    }
    fn spawn_notification(&self, mut tail: NotificationTail, poll_prefix: bool) {
        let cancellation = self.cancellation.clone();
        self.host.executor.spawn(async move {
            if poll_prefix {
                let immediate = futures_util::future::poll_fn(|context| {
                    Poll::Ready(Pin::new(&mut tail).poll(context))
                })
                .await;
                if immediate.is_ready() {
                    return;
                }
            }
            let outcome = tokio::select! {
                biased;
                _ = cancellation.cancelled() => Some(RecordedNotificationOutcome::Cancelled),
                _ = &mut tail => None,
            };
            if let Some(outcome) = outcome {
                tail.set_outcome(outcome);
            }
            drop(tail);
        });
    }
    fn registry_changed(
        &self,
        notice: ToolRegistryChangedNotice,
        link: Option<OperationReference>,
    ) {
        let observation = self
            .host
            .diagnostics
            .notification(RuntimeNotificationKind::RegistryChanged, link);
        let permit = match self.host.reserve_committed_notification(
            self.generation.clone(),
            &self.notification_closed,
            matches!(notice.change, ToolRegistryViewChange::Retired),
        ) {
            Ok(permit) => permit,
            Err(cause) => {
                observation.rejected(cause);
                return;
            }
        };
        self.spawn_notification(
            self.notification::<ToolRegistryChangedEvent>(
                notice,
                permit,
                observation,
                RecordedNotificationPhase::Tail,
            ),
            true,
        );
    }
    fn notify<E: Event<Output = ()>>(&self, args: E::Args, observation: super::diagnostics::Span) {
        let permit = match self
            .host
            .reserve_notification_prefix(self.generation.clone(), &self.notification_closed)
        {
            Ok(permit) => permit,
            Err(cause) => {
                observation.rejected(cause);
                return;
            }
        };
        let mut tail =
            self.notification::<E>(args, permit, observation, RecordedNotificationPhase::Prefix);
        let immediate = Pin::new(&mut tail).poll(&mut TaskContext::from_waker(
            futures_util::task::noop_waker_ref(),
        ));
        if immediate.is_pending() {
            let transfer = tail
                .permit
                .as_ref()
                .expect("owned notification prefix")
                .retain_tail();
            if let Err(cause) = transfer {
                tail.observation
                    .fact(OperationFact::NotificationRejected(cause));
                tail.set_outcome(if cause == RecordedNotificationRejection::Capacity {
                    RecordedNotificationOutcome::Capacity
                } else {
                    RecordedNotificationOutcome::Failed
                });
                // Keep the Prefix permit until actual future/capture Drop completes.
                drop(tail);
                return;
            }
            tail.observation.fact(OperationFact::NotificationPhase(
                RecordedNotificationPhase::Tail,
            ));
            self.host.snapshot_into(&tail.observation);
            self.spawn_notification(tail, false);
        }
    }
    fn binding<'a>(
        &self,
        prepared: &'a ToolPreparedCall,
    ) -> Result<&'a PreparedBinding, ToolRuntimeError> {
        let binding = prepared
            .binding::<PreparedBinding>()
            .ok_or(ToolRuntimeError::InvalidPreparation)?;
        if !Weak::ptr_eq(&binding.owner, &self.myself)
            || !std::ptr::eq(prepared.data(), binding.data.as_ref())
        {
            return Err(ToolRuntimeError::InvalidPreparation);
        }
        Ok(binding)
    }
    fn new_call(
        &self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> Result<Arc<Call>, ToolRuntimeError> {
        let trace = CallTrace::start(call.call_id.as_str(), &call.name);
        let diagnostics = self.host.diagnostics.call();
        let signal = CancellationToken::new();
        let fused = (|| {
            self.host.authority.validate_policy(context.access())?;
            if call.call_id.is_empty() {
                return Err(ToolRuntimeError::InvalidInput {
                    name: call.name.clone(),
                    detail: "a nonempty call identifier is required for trusted correlation".into(),
                });
            }
            let mut request = context.request().clone();
            request.cancellation_token = signal.clone();
            ToolCallContext::new(request, context.access().clone())
        })();
        let fused = match fused {
            Ok(value) => value,
            Err(error) => {
                trace.finish(Err(&error));
                diagnostics.complete(
                    OperationCompletion::new(super::diagnostics::error_outcome(&error))
                        .with_execution(OperationExecutionState::NotStarted),
                );
                return Err(error);
            }
        };
        let (completed, _) = watch::channel(None);
        Ok(Arc::new(Call {
            trace,
            diagnostics,
            context_data: super::context::ContextCollector::new(&self.host.limits),
            progress: super::progress::ProgressCollector::new(&self.host.limits),
            file_edits: super::file_edit::FileEditCollector::default(),
            invocation: ToolInvocationReference::new(),
            owner: Arc::new(()),
            call: Arc::new(call),
            context,
            fused,
            signal,
            info: OnceLock::new(),
            observed_registration: OnceLock::new(),
            subject_path: OnceLock::new(),
            effective: OnceLock::new(),
            permission_precheck: OnceLock::new(),
            kernel_approved: AtomicBool::new(false),
            started: AtomicBool::new(false),
            body_started_at: Mutex::new(None),
            execution_exception: AtomicBool::new(false),
            failure_notified: AtomicBool::new(false),
            rewrite_attempted: AtomicUsize::new(0),
            rewrite_applied: AtomicUsize::new(0),
            rewrite_registrations: OnceLock::new(),
            result: OnceLock::new(),
            notified: AtomicBool::new(false),
            completed,
            created: Instant::now(),
        }))
    }
    async fn work(
        &self,
        call: &Arc<Call>,
        ready: &mut Option<oneshot::Sender<ToolPreparedCall>>,
    ) -> Result<ToolOutcome, ToolRuntimeError> {
        call.boundary(self)?;
        let (entry, info) = call.diagnostics.sync(RuntimeOperationStage::Resolve, || {
            self.registry
                .bind_info(&call.call.name, call.context.access())
        })?;
        approval::check_source(&info)?;
        let source = info.source.clone();
        let _ = call.info.set(Arc::new(info));
        let _ = call.observed_registration.set(Arc::new(
            ToolInvocationRegistration::new(entry.registration.reference(), source)
                .with_subject(entry.definition.effect(), None),
        ));
        let limits = &self.host.limits;
        if !within_depth(&call.call.arguments, limits.max_json_depth.get()) {
            return Err(call.input_error("original input exceeds the configured JSON depth"));
        }
        let mut pending = Arc::new(call.call.arguments.clone());
        let mut applied_registrations = Vec::new();
        for rewriter in self
            .registry
            .rewrite_snapshot(call.context.access(), entry.definition.required_rewrites())?
        {
            call.boundary(self)?;
            self.registry.check_registration(
                &entry.registration,
                &call.call.name,
                call.context.access(),
            )?;
            call.rewrite_attempted.fetch_add(1, Ordering::Release);
            let input = Arc::new(ToolInputRewriteInput::new(
                call.call.clone(),
                call.context.access().caller().reference(),
                call.observed_registration
                    .get()
                    .expect("bound registration")
                    .clone(),
                pending.clone(),
                ToolCancellationView::new(call.signal.clone()),
                ToolCallOrigin::from_context(call.context.request()),
                entry
                    .definition
                    .required_rewrites()
                    .contains(&rewriter.registration),
            ));
            let rewritten = call
                .diagnostics
                .observe(
                    RuntimeOperationStage::Rewrite,
                    self.callback(
                        call,
                        super::rewrite::evaluate(
                            input,
                            &self.context,
                            rewriter.binding.namespace(),
                            rewriter.binding.routing().clone(),
                            limits.cancellation_poll,
                            limits.max_json_depth.get(),
                        ),
                        ToolRuntimeError::Unavailable,
                    ),
                )
                .await;
            call.boundary(self)?;
            self.registry.check_registration(
                &entry.registration,
                &call.call.name,
                call.context.access(),
            )?;
            pending = rewritten?;
            applied_registrations.push(rewriter.registration.clone());
            call.rewrite_applied.fetch_add(1, Ordering::Release);
        }
        call.boundary(self)?;
        self.registry.check_registration(
            &entry.registration,
            &call.call.name,
            call.context.access(),
        )?;
        call.rewrite_registrations
            .set(applied_registrations)
            .map_err(|_| ToolRuntimeError::InvalidPreparation)?;
        let effective = pending;
        if !within_depth(&effective, limits.max_json_depth.get()) {
            return Err(call.input_error("prepared input exceeds the configured JSON depth"));
        }
        let schema = entry
            .schema
            .as_ref()
            .ok_or_else(|| call.input_error("registration has no compiled schema"))?;
        call.diagnostics.sync(RuntimeOperationStage::Schema, || {
            if schema.validate(&effective) {
                Ok(())
            } else {
                Err(call.input_error("prepared input violates the registered schema"))
            }
        })?;
        call.diagnostics
            .sync(RuntimeOperationStage::ValidateInput, || {
                std::panic::catch_unwind(AssertUnwindSafe(|| {
                    entry.definition.validate_input(&effective)
                }))
                .map_err(|_| call.input_error("input validation panicked"))
                .and_then(|r| r)
            })?;
        call.boundary(self)?;
        self.registry.check_registration(
            &entry.registration,
            &call.call.name,
            call.context.access(),
        )?;
        call.effective
            .set(effective.clone())
            .map_err(|_| ToolRuntimeError::InvalidPreparation)?;
        let subject_path = call.diagnostics.sync(RuntimeOperationStage::Resolve, || {
            Ok(entry
                .definition
                .subject_path()
                .and_then(|resolve| resolve(&effective)))
        })?;
        call.subject_path
            .set(subject_path)
            .map_err(|_| ToolRuntimeError::InvalidPreparation)?;
        let mode = call.diagnostics.sync(RuntimeOperationStage::Mode, || {
            Ok(entry.definition.execution_mode(&effective))
        })?;
        let data = Arc::new(
            ToolPreparedData::new(
                call.call.clone(),
                effective,
                call.fused.clone(),
                call.info.get().expect("bound info").clone(),
                mode,
            )
            .with_rewrite_report(call.rewrite_report()),
        );
        // 权限检查在交出准备结果之前完成，使调用方能在放行前得知结论。
        // 纯检查结论保存到调用对象；Ask 在执行或内核审批域中处理。
        if call.permission_precheck.get().is_none() {
            let mut required = self.host.required_before.clone();
            required.extend_from_slice(entry.definition.required_before());
            let policies = Arc::new(
                self.registry
                    .before_snapshot(call.context.access(), &required)?,
            );
            let input = Arc::new(ToolPolicyInput::new(
                call.call.clone(),
                call.context.access().caller().reference(),
                invocation_registration(call),
                call.effective.get().expect("prepared input").clone(),
                ToolCancellationView::new(call.signal.clone()),
                ToolCallOrigin::from_context(call.context.request()),
            ));
            let mut decision = PreToolDecision::Allow;
            let mut ask_reasons = Vec::new();
            let failed;
            let mut owners = Vec::new();
            call.boundary(self)?;
            let evaluated = call
                .diagnostics
                .decision(
                    RuntimeOperationStage::Before,
                    self.callback(
                        call,
                        super::before::evaluate(
                            input,
                            &self.context,
                            self.host.limits.cancellation_poll,
                            &required,
                        ),
                        ToolRuntimeError::Unavailable,
                    ),
                    super::diagnostics::before_decision,
                )
                .await;
            call.boundary(self)?;
            match evaluated {
                Ok((next, missing, evaluated_owners)) => {
                    owners = evaluated_owners;
                    failed = !missing.is_empty();
                    if let PreToolDecision::Ask { reason } = &next {
                        ask_reasons.push(reason.clone());
                    }
                    decision = next;
                }
                Err(_) => failed = true,
            }
            call.diagnostics
                .fact(OperationFact::Decision(match &decision {
                    PreToolDecision::Allow | PreToolDecision::Ask { .. } if failed => {
                        RecordedDecision::Unavailable
                    }
                    PreToolDecision::Allow => RecordedDecision::Allow,
                    PreToolDecision::Deny { .. } => RecordedDecision::Deny,
                    PreToolDecision::Deferred { .. } if failed => RecordedDecision::Unavailable,
                    PreToolDecision::Deferred { .. } => RecordedDecision::Deferred,
                    PreToolDecision::Ask { .. } => RecordedDecision::Ask,
                }));
            let _ = call.permission_precheck.set(PermissionPrecheck {
                decision,
                ask_reasons,
                failed,
                policies,
                owners,
            });
        }
        let (dispatch, dispatched) = oneshot::channel();
        let prepared = ToolPreparedCall::new(
            data.clone(),
            PreparedBinding {
                owner: self.myself.clone(),
                data: data.clone(),
                registration: entry.registration.clone(),
                call: call.clone(),
                dispatch: Mutex::new(Some(dispatch)),
            },
        );
        let Some(sender) = ready.take() else {
            return Err(ToolRuntimeError::Unavailable);
        };
        if sender.send(prepared).is_err() {
            return Err(ToolRuntimeError::Cancelled);
        }
        self.wait_dispatch(call, dispatched).await?;
        call.boundary(self)?;
        // 复用纯检查结论；旧路径此时询问，内核路径已由提交门确认审批。
        let precheck = call
            .permission_precheck
            .get()
            .cloned()
            .ok_or(ToolRuntimeError::Unavailable)?;
        let PermissionPrecheck {
            decision,
            ask_reasons,
            failed,
            policies,
            owners,
        } = precheck;
        // 向用户发起询问所需的输入：与检查时使用的是同一份最终参数。
        let input = Arc::new(ToolPolicyInput::new(
            call.call.clone(),
            call.context.access().caller().reference(),
            invocation_registration(call),
            call.effective.get().expect("prepared input").clone(),
            ToolCancellationView::new(call.signal.clone()),
            ToolCallOrigin::from_context(call.context.request()),
        ));
        match decision {
            PreToolDecision::Deny { reason, code } => {
                return Ok(denied(reason, code));
            }
            PreToolDecision::Deferred { .. } if failed => {
                return Err(ToolRuntimeError::Unavailable);
            }
            PreToolDecision::Deferred { reason } => {
                return Ok(ToolOutcome::Deferred { reason });
            }
            PreToolDecision::Ask { .. } if failed => return Err(ToolRuntimeError::Unavailable),
            PreToolDecision::Ask { .. } => {
                if !call.kernel_approved.load(Ordering::Acquire) {
                    approval::bind(call, &input, &ask_reasons)?;
                    let ask_input = Arc::new(ToolAskInput::new(input.clone(), ask_reasons));
                    let resolution = call
                        .diagnostics
                        .decision(
                            RuntimeOperationStage::Ask,
                            self.callback(
                                call,
                                async {
                                    Ok(super::ask::evaluate(
                                        ask_input,
                                        &self.context,
                                        self.host.limits.cancellation_poll,
                                    )
                                    .await)
                                },
                                ToolRuntimeError::Unavailable,
                            ),
                            super::diagnostics::ask_decision,
                        )
                        .await?;
                    call.diagnostics
                        .fact(OperationFact::Decision(match &resolution {
                            AskResolution::Allow => RecordedDecision::Allow,
                            AskResolution::Rejected { .. } => RecordedDecision::Rejected,
                            AskResolution::Cancelled => RecordedDecision::Cancelled,
                            AskResolution::Unavailable => RecordedDecision::Unavailable,
                        }));
                    call.boundary(self)?;
                    match resolution {
                        AskResolution::Allow => {}
                        AskResolution::Rejected { reason } => {
                            return Ok(denied(reason, Some("user_denied".into())));
                        }
                        AskResolution::Cancelled => return Err(ToolRuntimeError::Cancelled),
                        AskResolution::Unavailable => return Err(ToolRuntimeError::Unavailable),
                    }
                }
            }
            PreToolDecision::Allow if failed => return Err(ToolRuntimeError::Unavailable),
            PreToolDecision::Allow => {}
        }
        approval::require_fresh_permission()?;
        let guards = self.registry.guards_snapshot(&entry.registration)?;
        for guard in entry.definition.guards() {
            call.boundary(self)?;
            let result = call
                .diagnostics
                .decision(
                    RuntimeOperationStage::Guards,
                    async {
                        let future =
                            std::panic::catch_unwind(AssertUnwindSafe(|| guard(input.clone())))
                                .map_err(|_| ToolRuntimeError::Unavailable)?;
                        self.control_callback(call, future).await
                    },
                    super::diagnostics::guard_decision,
                )
                .await?;
            call.diagnostics.fact(OperationFact::Decision(
                if matches!(&result, ToolGuardDecision::Deny { .. }) {
                    RecordedDecision::Deny
                } else {
                    RecordedDecision::Allow
                },
            ));
            call.boundary(self)?;
            if let ToolGuardDecision::Deny { reason } = result {
                return Ok(denied(reason, None));
            }
        }
        for guard in &guards.entries {
            call.boundary(self)?;
            let guard = guard.upgrade().ok_or(ToolRuntimeError::Unavailable)?;
            if !guard.is_ready() {
                return Err(ToolRuntimeError::Unavailable);
            }
            let result = call.diagnostics.decision(
                RuntimeOperationStage::Guards,
                async {
                    let future = std::panic::catch_unwind(AssertUnwindSafe(|| guard.binding.evaluate(input.clone())))
                        .map_err(|_| ToolRuntimeError::Unavailable)?;
                    tokio::pin!(future);
                    self.control_callback(call, async {
                        loop {
                            if !guard.is_ready() { return Err(ToolRuntimeError::Unavailable); }
                            tokio::select! {
                                biased;
                                _ = guard.binding.cancelled() => return Err(ToolRuntimeError::Unavailable),
                                result = &mut future => return result,
                                _ = tokio::time::sleep(self.host.limits.cancellation_poll) => {},
                            }
                        }
                    }).await
                },
                super::diagnostics::guard_decision,
            ).await?;
            call.boundary(self)?;
            if let ToolGuardDecision::Deny { reason } = result {
                return Ok(denied(reason, None));
            }
        }
        call.boundary(self)?;
        let mut required_after = self.host.required_after.clone();
        required_after.extend_from_slice(entry.definition.required_after());
        let after = self
            .registry
            .after_snapshot(call.context.access(), &required_after)?;
        // SDK state is inspected outside Core locks. The admission gate below
        // only rechecks exact instances and atomic run/revocation state.
        for guard in &guards.entries {
            if !guard.upgrade().is_some_and(|guard| guard.is_ready()) {
                return Err(ToolRuntimeError::Unavailable);
            }
        }
        if owners.iter().any(|owner| owner.is_cancelled()) {
            return Err(ToolRuntimeError::Unavailable);
        }
        let lease = self.registry.admit(
            &entry,
            &data,
            super::registry::AdmissionChecks {
                guards: &guards,
                before: &policies,
                ask: None,
                after: &after,
                rewritten: call
                    .rewrite_registrations
                    .get()
                    .expect("completed input rewriting"),
            },
        )?;
        super::owner::RegistrationAdmission {
            host: &self.host,
            owner: &call.owner,
        }
        .bind(&entry.registration)?;
        // Guard admission has finished. An admitted body keeps its definition
        // lease, not an unnecessary independent guard callback/producer owner.
        drop(guards);
        // `running` denotes entering execution, then the actual dispatch checks
        // cancellation again after finite notification work.
        self.notify::<ToolRunningEvent>(
            ToolRunningNotice {
                invocation: call.invocation.clone(),
                sequence: call.progress.control_sequence(),
                call: call.call.clone(),
                caller: call.context.access().caller().reference(),
                effective_arguments: call.effective.get().expect("prepared arguments").clone(),
                registration: invocation_registration(call),
                mode: data.mode(),
            },
            call.diagnostics
                .notice(RuntimeNotificationKind::Running, false),
        );
        call.boundary(self)?;
        if let (Some(admit), Some(session)) = (
            &self.host.dispatch_admission,
            &call.context.request().session_id,
        ) && !admit(
            session.as_str(),
            call.context.request().request_id.as_str(),
            call.call.call_id.as_str(),
            call.call.name.as_str(),
            call.effective.get().expect("prepared arguments").as_ref(),
        ) {
            return Err(ToolRuntimeError::InvalidPreparation);
        }
        let output = call
            .diagnostics
            .observe(
                RuntimeOperationStage::Execute,
                self.execute_stage(call.clone(), data, lease.entry.clone(), input.clone()),
            )
            .await
            .map_err(|error| error);
        if let Err(error) = &output
            && call.execution_exception.load(Ordering::Acquire)
        {
            call.failure(self, error).await;
        }
        let output = match output {
            Ok(output) => output,
            // 取消保持 Err 语义；其余执行失败走 after 出口，让 PostToolUseFailure 的
            // additionalContext 能同轮并入失败结果（对齐参考实现同轮可见）。
            Err(error) if matches!(error, ToolRuntimeError::Cancelled) => return Err(error),
            Err(error) => {
                let failure = ToolResult {
                    content: error.to_string(),
                    structured: None,
                    truncated: false,
                    is_error: true,
                };
                let raw = ToolRawOutput::new(serde_json::json!({ "error": error.to_string() }));
                let governed =
                    super::after::govern(self, call, &after, input, raw, failure).await?;
                return Ok(ToolOutcome::Completed(governed));
            }
        };
        match output {
            ToolBodyOutput::Produced(raw) => {
                let result =
                    call.diagnostics
                        .sync(RuntimeOperationStage::DescribeOutput, || {
                            std::panic::catch_unwind(AssertUnwindSafe(|| {
                                lease.entry.definition.describe_output(&raw)
                            }))
                            .map_err(|_| ToolRuntimeError::Execution {
                                detail: "tool output descriptor panicked".into(),
                            })
                            .and_then(|r| r)
                        })?;
                let governed = super::after::govern(self, call, &after, input, raw, result).await?;
                Ok(ToolOutcome::Completed(governed))
            }
            ToolBodyOutput::Denied { reason, code } => Ok(ToolOutcome::Denied { reason, code }),
        }
        // All callback futures, the dispatch lease, and captured definitions
        // are dropped before this function returns to the result exit.
    }
    /// Read-only guards may be cancelled; actual tool executors continue to use
    /// the cooperative callback owner below and are never dropped by this path.
    async fn control_callback<T>(
        &self,
        call: &Call,
        future: impl Future<Output = Result<T, ToolRuntimeError>> + Send,
    ) -> Result<T, ToolRuntimeError> {
        let future = AssertUnwindSafe(future).catch_unwind();
        tokio::pin!(future);
        let mut poll = tokio::time::interval(self.host.limits.cancellation_poll);
        let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(
            call.context.request().deadline,
        ));
        tokio::pin!(deadline);
        loop {
            if let Err(error) = call.boundary(self) {
                call.signal.cancel();
                return Err(error);
            }
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => { call.signal.cancel(); return Err(ToolRuntimeError::Unavailable); },
                _ = &mut deadline => { call.signal.cancel(); return Err(ToolRuntimeError::Timeout); },
                result = &mut future => return result.unwrap_or(Err(ToolRuntimeError::Unavailable)),
                _ = poll.tick() => {},
            }
        }
    }
    async fn callback<T>(
        &self,
        call: &Call,
        future: impl Future<Output = Result<T, ToolRuntimeError>> + Send,
        panic_error: ToolRuntimeError,
    ) -> Result<T, ToolRuntimeError> {
        let future = AssertUnwindSafe(future).catch_unwind();
        tokio::pin!(future);
        let mut poll = tokio::time::interval(self.host.limits.cancellation_poll);
        let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(
            call.context.request().deadline,
        ));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                biased;
                result = &mut future => return result.unwrap_or(Err(panic_error)),
                _ = self.cancellation.cancelled() => {
                    call.signal.cancel();
                    return future.await.unwrap_or(Err(panic_error));
                }
                _ = &mut deadline => {
                    call.signal.cancel();
                    return future.await.unwrap_or(Err(panic_error));
                }
                _ = poll.tick() => if call.boundary(self).is_err() {
                    call.signal.cancel();
                    return future.await.unwrap_or(Err(panic_error));
                }
            }
        }
    }
    async fn wait_dispatch(
        &self,
        call: &Call,
        mut dispatched: oneshot::Receiver<()>,
    ) -> Result<(), ToolRuntimeError> {
        let mut poll = tokio::time::interval(self.host.limits.cancellation_poll);
        let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(
            call.context.request().deadline,
        ));
        tokio::pin!(deadline);
        loop {
            call.boundary(self)?;
            tokio::select! {
                biased;
                result = &mut dispatched => return result.map_err(|_| ToolRuntimeError::Cancelled),
                _ = self.cancellation.cancelled() => return Err(ToolRuntimeError::Unavailable),
                _ = &mut deadline => return Err(ToolRuntimeError::Timeout),
                _ = poll.tick() => {},
            }
        }
    }
}

impl Call {
    fn mark_started(&self) {
        self.started.store(true, Ordering::Release);
    }

    pub(super) fn mark_body_started(&self) {
        self.mark_started();
        let _ = self
            .body_started_at
            .lock()
            .map(|mut started| *started = Some(Instant::now()));
    }

    pub(super) fn execution_duration_ms(&self) -> Option<u64> {
        let started_at = self.body_started_at.lock().ok()?.clone()?;
        Some(started_at.elapsed().as_millis().min(u64::MAX as u128) as u64)
    }
}

/// Drop the actual listener future and its callback claims before releasing
/// notification owner, including timeout, generation close and executor exit.
struct NotificationTail {
    future: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    permit: Option<NotificationPermit>,
    observation: super::diagnostics::Span,
    outcome: Arc<Mutex<RecordedNotificationOutcome>>,
    settled: bool,
}
impl NotificationTail {
    fn set_outcome(&self, value: RecordedNotificationOutcome) {
        if let Ok(mut outcome) = self.outcome.lock() {
            *outcome = value;
        }
    }
    fn settle(&mut self) {
        if self.settled {
            return;
        }
        self.settled = true;
        if std::panic::catch_unwind(AssertUnwindSafe(|| drop(self.future.take()))).is_err() {
            self.set_outcome(RecordedNotificationOutcome::Panicked);
        }
        drop(self.permit.take());
        let outcome = self
            .outcome
            .lock()
            .map(|o| *o)
            .unwrap_or(RecordedNotificationOutcome::Failed);
        self.observation.fact(OperationFact::Notification(outcome));
        self.observation.outcome(match outcome {
            RecordedNotificationOutcome::Delivered => OperationOutcome::Success,
            RecordedNotificationOutcome::Cancelled => OperationOutcome::Cancelled,
            RecordedNotificationOutcome::Timeout => OperationOutcome::Timeout,
            RecordedNotificationOutcome::Panicked => OperationOutcome::Panic,
            RecordedNotificationOutcome::Capacity | RecordedNotificationOutcome::Failed => {
                OperationOutcome::Error(OperationErrorClass::Unavailable)
            }
        });
    }
}
impl Future for NotificationTail {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<()> {
        let result = self
            .future
            .as_mut()
            .expect("active notification")
            .as_mut()
            .poll(context);
        if result.is_ready() {
            self.settle();
        }
        result
    }
}
impl Drop for NotificationTail {
    fn drop(&mut self) {
        self.settle();
    }
}

/// 放行之前完成的权限检查结论。
#[derive(Clone)]
pub(super) struct PermissionPrecheck {
    policies: Arc<super::registry::BeforeSnapshot>,
    owners: Vec<cordis_plugin_sdk::GenerationCancellation>,
    /// 各监听方合并后的最严格结论。
    pub(super) decision: PreToolDecision,
    /// 结论为「需要询问」时的原因列表。
    pub(super) ask_reasons: Vec<String>,
    /// 检查过程本身出错或有所需策略缺席：此时不得执行。
    pub(super) failed: bool,
}

pub(super) struct Call {
    trace: CallTrace,
    pub(super) diagnostics: super::diagnostics::Span,
    pub(super) context_data: Arc<super::context::ContextCollector>,
    progress: super::progress::ProgressCollector,
    file_edits: super::file_edit::FileEditCollector,
    invocation: ToolInvocationReference,
    pub(super) owner: Arc<()>,
    call: Arc<ToolCall>,
    context: ToolCallContext,
    fused: ToolCallContext,
    signal: CancellationToken,
    info: OnceLock<Arc<ToolInfo>>,
    observed_registration: OnceLock<Arc<ToolInvocationRegistration>>,
    subject_path: OnceLock<Option<String>>,
    effective: OnceLock<Arc<serde_json::Value>>,
    /// 放行之前完成的权限检查结论；只设置一次，放行后复用而不重复征询。
    pub(super) permission_precheck: OnceLock<PermissionPrecheck>,
    kernel_approved: AtomicBool,
    started: AtomicBool,
    body_started_at: Mutex<Option<Instant>>,
    execution_exception: AtomicBool,
    failure_notified: AtomicBool,
    rewrite_attempted: AtomicUsize,
    rewrite_applied: AtomicUsize,
    rewrite_registrations: OnceLock<Vec<ToolInputRewriteRegistration>>,
    result: OnceLock<Arc<ToolInvocationResult>>,
    notified: AtomicBool,
    completed: watch::Sender<Option<Arc<ToolInvocationResult>>>,
    created: Instant,
}
impl Call {
    pub(super) fn feedback(self: &Arc<Self>, engine: &RuntimeEngine) -> ToolExecutionFeedback {
        let call = Arc::downgrade(self);
        let engine = engine.myself.clone();
        ToolExecutionFeedback::new(move |report| {
            let call = call.upgrade().ok_or(ToolRuntimeError::Unavailable)?;
            match report {
                ToolExecutionReport::Context(value) => call.context_data.append(vec![value]),
                ToolExecutionReport::Progress { channel, delta } => {
                    let engine = engine.upgrade().ok_or(ToolRuntimeError::Unavailable)?;
                    if let Some((sequence, progress)) =
                        call.progress.accept(channel, delta, Instant::now())?
                    {
                        call.publish_progress(&engine, sequence, progress, false);
                    }
                    Ok(())
                }
                ToolExecutionReport::FileEdit(edit) => match call.file_edits.accept(edit) {
                    Some(true) => Ok(()),
                    Some(false) => Err(ToolRuntimeError::InvalidInput {
                        name: call.call.name.clone(),
                        detail: "a reported file path must not be empty".into(),
                    }),
                    None => Err(ToolRuntimeError::Unavailable),
                },
            }
        })
    }
    fn publish_progress(
        &self,
        engine: &RuntimeEngine,
        sequence: u64,
        progress: ToolProgress,
        follows: bool,
    ) {
        // 公开进度与插件级通知来自同一次上报：先写会话事件流，再通知监听器。
        if let Some(fields) = super::progress_publication::ProgressFields::parse(&progress.delta) {
            super::progress_publication::publish_progress(
                &engine.context,
                self.context.request(),
                self.call.call_id.as_str(),
                &fields,
            );
        }
        engine.notify::<ToolProgressEvent>(
            ToolProgressNotice {
                invocation: self.invocation.clone(),
                sequence,
                call_id: self.call.call_id.clone(),
                message_id: self.context.request().tool_message_id.clone(),
                caller: self.context.access().caller().reference(),
                registration: self
                    .observed_registration
                    .get()
                    .expect("reporting execution is bound")
                    .clone(),
                progress: Arc::new(progress),
            },
            self.diagnostics
                .notice(RuntimeNotificationKind::Progress, follows),
        );
    }
    async fn failure(&self, engine: &RuntimeEngine, error: &ToolRuntimeError) {
        if self.failure_notified.swap(true, Ordering::AcqRel) {
            return;
        }
        engine.notify::<ToolFailureEvent>(
            ToolFailureNotice {
                invocation: self.invocation.clone(),
                sequence: self.progress.control_sequence(),
                failure: Arc::new(ToolExecutionFailure::new(
                    self.call.clone(),
                    self.context.access().caller().reference(),
                    self.effective.get().expect("execution is prepared").clone(),
                    self.observed_registration
                        .get()
                        .expect("execution is bound")
                        .clone(),
                    error.clone(),
                    if self.started.load(Ordering::Acquire) {
                        ToolExecutionState::Unknown
                    } else {
                        ToolExecutionState::NotStarted
                    },
                )),
            },
            self.diagnostics
                .notice(RuntimeNotificationKind::Failure, false),
        );
    }
    fn rewrite_report(&self) -> ToolInputRewriteReport {
        let applied = self.rewrite_applied.load(Ordering::Acquire);
        let attempted = self.rewrite_attempted.load(Ordering::Acquire);
        ToolInputRewriteReport::new(attempted, applied).expect("runtime rewrite count invariant")
    }
    fn input_error(&self, detail: &str) -> ToolRuntimeError {
        ToolRuntimeError::InvalidInput {
            name: self.call.name.clone(),
            detail: detail.into(),
        }
    }
    fn boundary(&self, engine: &RuntimeEngine) -> Result<(), ToolRuntimeError> {
        engine.require_active()?;
        if self.context.request().is_cancelled() {
            return Err(ToolRuntimeError::Cancelled);
        }
        if Instant::now() >= self.context.request().deadline {
            return Err(ToolRuntimeError::Timeout);
        }
        if self.signal.is_cancelled() {
            return Err(ToolRuntimeError::Cancelled);
        }
        Ok(())
    }
    async fn finish(
        &self,
        engine: &RuntimeEngine,
        outcome: Result<ToolOutcome, ToolRuntimeError>,
    ) -> Arc<ToolInvocationResult> {
        let mut frozen_here = false;
        let mut final_progress = Vec::new();
        let result = self
            .result
            .get_or_init(|| {
                frozen_here = true;
                let context = self.context_data.seal();
                final_progress = self.progress.seal();
                // Sealed with the result: a later report cannot claim a change
                // this frozen result does not carry.
                let file_edits = self.file_edits.seal();
                let execution = if !self.started.load(Ordering::Acquire) {
                    ToolExecutionState::NotStarted
                } else if outcome.is_ok() {
                    ToolExecutionState::Returned
                } else {
                    ToolExecutionState::Unknown
                };
                // Only a completed, non-error call keeps the file changes its
                // body reported; a denied or failed call publishes none.
                let outcome_is_completed = matches!(
                    outcome,
                    Ok(ToolOutcome::Completed(ref output)) if !output.is_error
                );
                Arc::new(
                    ToolInvocationResult::new(
                        self.call.clone(),
                        self.context.access().caller().reference(),
                        self.effective.get().cloned(),
                        self.observed_registration
                            .get()
                            .map(|_| invocation_registration(self)),
                        outcome.map_err(|error| error),
                        execution,
                    )
                    .with_rewrite_report(self.rewrite_report())
                    .with_deferred_context(context)
                    .with_file_edits(if outcome_is_completed {
                        file_edits
                    } else {
                        Vec::new()
                    }),
                )
            })
            .clone();
        // The unique initializer has released the OnceLock. Recording ends the
        // same call from its actual frozen value, never from a second waiter.
        if frozen_here {
            self.trace.finish(result.outcome().as_ref());
            self.diagnostics.fact(OperationFact::Rewrite {
                attempted: self.rewrite_attempted.load(Ordering::Acquire) as u64,
                applied: self.rewrite_applied.load(Ordering::Acquire) as u64,
            });
            engine.host.snapshot_into(&self.diagnostics);
            self.diagnostics.invocation(&result);
            // The result already reaches the model, so this is diagnostic detail
            // only. The outcome is the same closed category the operation record
            // uses; the error text itself is never logged because its Display
            // form can carry tool arguments.
            let outcome = match result.outcome() {
                Ok(ToolOutcome::Completed(_)) => OperationOutcome::Success,
                Ok(ToolOutcome::Denied { .. }) => OperationOutcome::Denied,
                Ok(ToolOutcome::Deferred { .. }) => OperationOutcome::Abandoned,
                Err(error) => super::diagnostics::error_outcome(error),
            };
            agent_telemetry::event!(
                Debug,
                "tool_call_finished",
                call_id = self.call.call_id.as_str(),
                optional_session_id = self
                    .context
                    .request()
                    .session_id
                    .as_ref()
                    .map(|id| id.as_str()),
                duration_ms = self.created.elapsed().as_millis() as u64,
            );
            tracing::debug!(
                target: super::LOG_TARGET,
                call_id = %super::observation::call_id(self.call.call_id.as_str()),
                tool_name = %self.call.name,
                outcome = ?outcome,
                elapsed_ms = self.created.elapsed().as_millis() as u64,
                rewrite_applied = self.rewrite_applied.load(Ordering::Acquire),
                "tool_call_finished"
            );
            for (sequence, data) in final_progress {
                self.publish_progress(engine, sequence, data, true);
            }
            // 文件变更只在调用成功后发布，与结果同时冻结；失败的调用没有变更可报。
            for edit in result.file_edits() {
                super::file_edit_publication::publish_file_edit(
                    &engine.context,
                    self.context.request(),
                    self.call.call_id.as_str(),
                    self.call.name.as_str(),
                    edit,
                );
            }
        }
        if !self.notified.swap(true, Ordering::AcqRel) {
            engine.notify::<ToolResultEvent>(
                ToolResultNotice {
                    invocation: self.invocation.clone(),
                    sequence: self.progress.result_sequence(),
                    result: result.clone(),
                },
                self.diagnostics
                    .notice(RuntimeNotificationKind::Result, true),
            );
        }
        self.completed.send_replace(Some(result.clone()));
        result
    }
    async fn completion(&self) -> Result<Arc<ToolInvocationResult>, ToolRuntimeError> {
        let mut receiver = self.completed.subscribe();
        receiver
            .wait_for(Option::is_some)
            .await
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let result = receiver
            .borrow()
            .as_ref()
            .expect("completion predicate")
            .clone();
        Ok(result)
    }
}
/// The observation-plane registration bound to one prepared call. The subject
/// is resolved once from rewritten effective arguments; later reads reuse it.
fn invocation_registration(call: &Call) -> Arc<ToolInvocationRegistration> {
    let bound = call
        .observed_registration
        .get()
        .expect("bound registration")
        .clone();
    match call.subject_path.get() {
        Some(subject) => Arc::new(
            (*bound)
                .clone()
                .with_subject(bound.effect(), subject.clone()),
        ),
        None => bound,
    }
}

struct PreparedBinding {
    owner: Weak<RuntimeEngine>,
    data: Arc<ToolPreparedData>,
    registration: ToolRegistration,
    call: Arc<Call>,
    dispatch: Mutex<Option<oneshot::Sender<()>>>,
}
struct AbandonedPrepare(CancellationToken, bool);
impl Drop for AbandonedPrepare {
    fn drop(&mut self) {
        if !self.1 {
            self.0.cancel();
        }
    }
}

impl ToolCatalog for RuntimeEngine {
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        let observation = self
            .host
            .diagnostics
            .root(OperationKind::Registry(RegistryOperation::Register));
        let result = (|| {
            self.require_active()?;
            let schema = InputSchema::compile(
                &definition.input_schema,
                self.host.limits.max_json_depth.get(),
            )?;
            self.registry.register_precompiled(
                scope,
                definition,
                options,
                Some(schema),
                None,
                &observation,
            )
        })();
        observation.result(result)
    }
    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        self.check_catalog_active(OperationKind::Registry(RegistryOperation::Unregister))?;
        self.registry.unregister(registration)
    }
    fn schemas(&self, query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        self.check_catalog_active(OperationKind::Query(QueryOperation::Schemas))?;
        self.registry.schemas(query)
    }
    fn lookup(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        self.check_catalog_active(OperationKind::Query(QueryOperation::Lookup))?;
        self.registry.lookup(name, access)
    }
}
impl RuntimeEngine {
    pub(crate) fn register_presented(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
        presentation: super::registry::ToolPresentation,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        let observation = self
            .host
            .diagnostics
            .root(OperationKind::Registry(RegistryOperation::Register));
        let result = (|| {
            self.require_active()?;
            let schema = InputSchema::compile(
                &definition.input_schema,
                self.host.limits.max_json_depth.get(),
            )?;
            self.registry.register_with_presentation(
                scope,
                definition,
                options,
                presentation,
                Some(schema),
                &observation,
            )
        })();
        observation.result(result)
    }
    pub(crate) fn discover_for_session(
        &self,
        session: &core_contracts::SessionId,
        names: &std::collections::BTreeSet<ToolName>,
        access: &ToolAccessPolicy,
    ) -> Result<super::registry::DiscoveryReceipt, ToolRuntimeError> {
        self.check_catalog_active(OperationKind::Query(QueryOperation::Schemas))?;
        self.registry.discover_for_session(session, names, access)
    }
    pub(crate) fn deferred_infos(
        &self,
        access: &ToolAccessPolicy,
    ) -> Result<Vec<(ToolInfo, super::registry::ToolPresentation)>, ToolRuntimeError> {
        self.check_catalog_active(OperationKind::Query(QueryOperation::Lookup))?;
        self.registry.deferred_presented(access)
    }

    /// Character volume of the deferrable registrations visible under one policy.
    pub(crate) fn deferrable_chars(
        &self,
        access: &ToolAccessPolicy,
    ) -> Result<u64, ToolRuntimeError> {
        self.check_catalog_active(OperationKind::Query(QueryOperation::Lookup))?;
        self.registry.deferrable_chars(access)
    }
}
impl tool_execution_contracts::ToolRuntimeBackend for RuntimeEngine {
    fn drain_registration<'a>(
        &'a self,
        registration: &'a ToolRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async move {
            self.host.authority.validate_scope(registration.scope())?;
            self.host.drain_registration(registration).await
        })
    }
    fn register_guard(
        &self,
        binding: tool_execution_contracts::ToolGuardBinding,
    ) -> Result<ToolGuardRegistration, ToolRuntimeError> {
        self.require_active()?;
        self.registry.register_guard(binding)
    }
    fn unregister_guard(
        &self,
        registration: &ToolGuardRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.require_active()?;
        self.registry.unregister_guard(registration)
    }
    fn register_after(
        &self,
        binding: tool_execution_contracts::ToolAfterBinding,
    ) -> Result<ToolAfterRegistration, ToolRuntimeError> {
        self.require_active()?;
        self.registry.register_after(binding)
    }
    fn unregister_after(
        &self,
        registration: &ToolAfterRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.require_active()?;
        self.registry.unregister_after(registration)
    }
    fn drain_after<'a>(
        &'a self,
        registration: &'a ToolAfterRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async move {
            self.host.authority.validate_scope(registration.scope())?;
            self.host.drain_after(registration).await
        })
    }
    fn register_rewrite(
        &self,
        binding: tool_execution_contracts::ToolInputRewriteBinding,
    ) -> Result<ToolInputRewriteRegistration, ToolRuntimeError> {
        self.require_active()?;
        self.registry.register_rewrite(binding)
    }
    fn unregister_rewrite(
        &self,
        registration: &ToolInputRewriteRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.require_active()?;
        self.registry.unregister_rewrite(registration)
    }
    fn register_execution(
        &self,
        binding: tool_execution_contracts::ToolExecutionBinding,
    ) -> Result<ToolExecutionRegistration, ToolRuntimeError> {
        self.require_active()?;
        self.registry.register_execution(binding)
    }
    fn unregister_execution(
        &self,
        registration: &ToolExecutionRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.require_active()?;
        self.registry.unregister_execution(registration)
    }
    fn drain_execution<'a>(
        &'a self,
        registration: &'a ToolExecutionRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async move {
            self.host.authority.validate_scope(registration.scope())?;
            self.host.drain_execution(registration).await
        })
    }
    fn register_ask(
        &self,
        binding: tool_execution_contracts::ToolAskBinding,
    ) -> Result<ToolAskRegistration, ToolRuntimeError> {
        self.require_active()?;
        self.registry.register_ask(binding)
    }
    fn unregister_ask(&self, registration: &ToolAskRegistration) -> Result<bool, ToolRuntimeError> {
        self.require_active()?;
        self.registry.unregister_ask(registration)
    }
    fn register_before(
        &self,
        binding: tool_execution_contracts::ToolBeforeBinding,
    ) -> Result<ToolBeforeRegistration, ToolRuntimeError> {
        self.require_active()?;
        self.registry.register_before(binding)
    }
    fn unregister_before(
        &self,
        registration: &ToolBeforeRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.require_active()?;
        self.registry.unregister_before(registration)
    }
}

fn denied(reason: String, code: Option<String>) -> ToolOutcome {
    ToolOutcome::Denied {
        reason,
        code: code.or(Some("policy_denied".into())),
    }
}
impl RuntimeEngine {
    fn prepare_call(
        &self,
        call: Arc<Call>,
        transfer: approval::Transfer,
    ) -> impl Future<Output = Result<ToolPreparation, ToolRuntimeError>> {
        // Both spawned owners capture this child before the caller gets Ready.
        agent_observation::in_turn(call.trace.context(), async move {
            let permit = match self.require_active().and_then(|_| {
                self.host.reserve(
                    self.generation.clone(),
                    call.signal.clone(),
                    call.owner.clone(),
                )
            }) {
                Ok(permit) => permit,
                Err(error) => {
                    return Ok(ToolPreparation::Finished(
                        call.finish(self, Err(error)).await,
                    ));
                }
            };
            let owner = self.myself.upgrade().ok_or(ToolRuntimeError::Unavailable)?;
            let (ready, readiness) = oneshot::channel();
            let running_call = call.clone();
            let worker_owner = owner.clone();
            let worker = self.host.executor.spawn(in_call_owner(
                Arc::downgrade(&self.host),
                call.owner.clone(),
                async move {
                    let mut ready = Some(ready);
                    let outcome = transfer
                        .run(worker_owner.work(&running_call, &mut ready))
                        .await;
                    running_call.finish(&worker_owner, outcome).await;
                    drop(ready);
                },
            ));
            let observed = call.clone();
            self.host.executor.spawn(in_call_owner(
                Arc::downgrade(&self.host),
                call.owner.clone(),
                async move {
                    if worker.await.is_err() {
                        observed
                            .finish(
                                &owner,
                                Err(ToolRuntimeError::Execution {
                                    detail: "runtime call worker stopped".into(),
                                }),
                            )
                            .await;
                    }
                    permit.complete();
                },
            ));
            let mut abandoned = AbandonedPrepare(call.signal.clone(), false);
            let result = match readiness.await {
                Ok(prepared) => ToolPreparation::Ready(prepared),
                Err(_) => ToolPreparation::Finished(call.completion().await?),
            };
            abandoned.1 = true;
            Ok(result)
        })
    }
}

impl ToolGateway for RuntimeEngine {
    fn prepare<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> ToolPreparationFuture<'a> {
        Box::pin(async move {
            let transfer = approval::Transfer::capture();
            let call = self.new_call(call, context)?;
            self.prepare_call(call, transfer).await
        })
    }
    fn execution_mode(
        &self,
        prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        let observation = self
            .host
            .diagnostics
            .root(OperationKind::Query(QueryOperation::Mode));
        let result = (|| {
            let binding = self.binding(prepared)?;
            binding.call.boundary(self)?;
            if binding.call.result.get().is_some() {
                return Err(ToolRuntimeError::Unavailable);
            }
            self.registry.check_registration(
                &binding.registration,
                &prepared.data().call().name,
                prepared.data().context().access(),
            )?;
            Ok(prepared.data().mode())
        })();
        observation.result(result)
    }
    fn invoke<'a>(
        &'a self,
        prepared: ToolPreparedCall,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        Box::pin(async move {
            let binding = self.binding(&prepared)?;
            if let Some(dispatch) = binding
                .dispatch
                .lock()
                .map_err(|_| ToolRuntimeError::Unavailable)?
                .take()
            {
                let _ = dispatch.send(());
            }
            binding.call.completion().await
        })
    }
    fn reject<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
        error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        Box::pin(async move {
            let call = self.new_call(call, context)?;
            Ok(
                agent_observation::in_turn(call.trace.context(), call.finish(self, Err(error)))
                    .await,
            )
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/engine.rs"]
mod tests;

/// Reads the verdict from the issuing runtime's opaque preparation token.
pub(crate) fn prepared_verdict(
    token: &ToolPreparedCall,
) -> crate::kernel_tool_port::PermissionVerdict {
    use crate::kernel_tool_port::PermissionVerdict;
    let Some(binding) = token.binding::<PreparedBinding>() else {
        return PermissionVerdict::Unavailable;
    };
    let Some(check) = binding.call.permission_precheck.get() else {
        return PermissionVerdict::Unavailable;
    };
    if check.failed {
        return PermissionVerdict::Unavailable;
    }
    match &check.decision {
        PreToolDecision::Allow => PermissionVerdict::Allow,
        PreToolDecision::Deny { reason, .. } => PermissionVerdict::Deny {
            reason: reason.clone(),
        },
        PreToolDecision::Deferred { reason } => PermissionVerdict::Deferred {
            reason: reason.clone(),
        },
        PreToolDecision::Ask { .. } => PermissionVerdict::Ask {
            reasons: check.ask_reasons.clone(),
        },
    }
}

/// Only the permit-verifying ToolPort may discharge an already approved Ask.
pub(crate) fn approve_prepared(token: &ToolPreparedCall) -> Result<(), ToolRuntimeError> {
    let binding = token
        .binding::<PreparedBinding>()
        .ok_or(ToolRuntimeError::InvalidPreparation)?;
    binding.call.kernel_approved.store(true, Ordering::Release);
    Ok(())
}
