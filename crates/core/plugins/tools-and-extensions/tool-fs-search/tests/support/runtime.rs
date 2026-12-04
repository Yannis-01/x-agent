#![allow(dead_code)]
#[path = "observation.rs"]
mod observation;
#[path = "output.rs"]
mod output;
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::*;
use core_contracts::*;
use observability_service_contracts::OperationRecorder;
pub use observation::test_recorder;
pub use output::{raw_text, text_descriptor};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    convert::Infallible,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

pub fn limits(capacity: usize) -> ToolRuntimeLimits {
    ToolRuntimeLimits {
        max_active: NonZeroUsize::new(capacity).unwrap(),
        max_notification_tasks: NonZeroUsize::new(4).unwrap(),
        max_registrations: NonZeroUsize::new(64).unwrap(),
        max_before_policies: NonZeroUsize::new(32).unwrap(),
        max_guards: NonZeroUsize::new(32).unwrap(),
        max_ask_handlers: NonZeroUsize::new(32).unwrap(),
        max_execution_extensions: NonZeroUsize::new(32).unwrap(),
        max_execution_tasks: NonZeroUsize::new(64).unwrap(),
        max_input_rewriters: NonZeroUsize::new(32).unwrap(),
        max_after_policies: NonZeroUsize::new(32).unwrap(),
        max_after_value_bytes: NonZeroUsize::new(4194304).unwrap(),
        max_context_entries: NonZeroUsize::new(16).unwrap(),
        max_context_bytes: NonZeroUsize::new(4096).unwrap(),
        governance_timeout: Duration::from_secs(2),
        max_progress_channels: NonZeroUsize::new(8).unwrap(),
        max_progress_channel_bytes: NonZeroUsize::new(64).unwrap(),
        max_progress_delta_bytes: NonZeroUsize::new(1024).unwrap(),
        max_progress_tail_bytes: NonZeroUsize::new(4096).unwrap(),
        max_progress_tail_entries: NonZeroUsize::new(8).unwrap(),
        progress_interval: Duration::from_millis(20),
        max_error_bytes: NonZeroUsize::new(128).unwrap(),
        max_schema_bytes: NonZeroUsize::new(4096).unwrap(),
        max_schema_cache_entries: NonZeroUsize::new(32).unwrap(),
        max_schema_cache_bytes: NonZeroUsize::new(262_144).unwrap(),
        max_input_bytes: NonZeroUsize::new(4096).unwrap(),
        max_json_depth: NonZeroUsize::new(32).unwrap(),
        cancellation_poll: Duration::from_millis(2),
        retirement_timeout: Duration::from_millis(100),
        notification_timeout: Duration::from_millis(30),
    }
}
pub fn lookup<S: Service>(context: &Context) -> Option<Arc<S>> {
    let service = context.get::<S>().ok()?;
    Some(Arc::clone(service.trace(context.clone()).original()))
}

pub struct Fixture {
    pub runtime: Runtime,
    pub context: Context,
    pub authority: ToolAuthority,
    pub host: Arc<ToolRuntimeHost>,
    pub fiber: FiberHandle,
    pub service: Arc<ToolRuntimeService>,
    rewriters: Mutex<Vec<FiberHandle>>,
}
impl Fixture {
    pub async fn new(capacity: usize) -> Self {
        Self::with_limits(limits(capacity)).await
    }
    pub async fn with_limits(limits: ToolRuntimeLimits) -> Self {
        Self::with_required(limits, Vec::new()).await
    }
    pub async fn with_required(limits: ToolRuntimeLimits, required: Vec<ToolPolicyId>) -> Self {
        Self::with_policies(limits, required, Vec::new()).await
    }
    pub async fn with_required_after(
        limits: ToolRuntimeLimits,
        required: Vec<ToolPolicyId>,
    ) -> Self {
        Self::with_policies(limits, Vec::new(), required).await
    }
    async fn with_policies(
        limits: ToolRuntimeLimits,
        required: Vec<ToolPolicyId>,
        required_after: Vec<ToolPolicyId>,
    ) -> Self {
        Self::with_recording(limits, required, required_after, test_recorder()).await
    }
    pub async fn with_recording(
        limits: ToolRuntimeLimits,
        required: Vec<ToolPolicyId>,
        required_after: Vec<ToolPolicyId>,
        recorder: OperationRecorder,
    ) -> Self {
        let authority = ToolAuthority::new();
        let host = Arc::new(
            ToolRuntimeHost::new(
                authority.verifier(),
                limits,
                tokio::runtime::Handle::current(),
                recorder,
            )
            .unwrap()
            .with_required_before(required)
            .unwrap()
            .with_required_after(required_after)
            .unwrap(),
        );
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        let fiber = context
            .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host.clone()).unwrap())
            .await
            .unwrap();
        let service = lookup::<ToolRuntimeService>(&context).unwrap();
        Self {
            runtime,
            context,
            authority,
            host,
            fiber,
            service,
            rewriters: Mutex::new(Vec::new()),
        }
    }
    pub fn policy(&self) -> ToolAccessPolicy {
        ToolAccessPolicy::new(
            self.authority
                .caller("unfamiliar-caller".into(), "session".into(), vec![])
                .unwrap(),
            self.authority.root_scope(),
            None,
            BTreeSet::new(),
        )
        .unwrap()
    }
    pub fn context_for(&self, access: ToolAccessPolicy) -> ToolCallContext {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(3),
            "subject".into(),
        );
        request.session_id = Some("session".into());
        ToolCallContext::new(request, access).unwrap()
    }
    pub fn call_context(&self) -> ToolCallContext {
        self.context_for(self.policy())
    }
    pub async fn register_with_rewriter(
        &self,
        definition: ToolDefinition,
        rewriter: ToolInputRewriter,
    ) -> ToolRegistration {
        let output = Arc::new(Mutex::new(None));
        let fiber = self
            .context
            .plugin(
                RewrittenToolPlugin,
                RewrittenToolConfig {
                    scope: self.authority.root_scope(),
                    definition,
                    rewriter,
                    output: output.clone(),
                },
            )
            .await
            .unwrap();
        self.rewriters.lock().unwrap().push(fiber);
        output.lock().unwrap().take().unwrap()
    }
    pub async fn install_rewriter(
        &self,
        scope: ScopeKey,
        priority: i64,
        rewriter: ToolInputRewriter,
    ) -> (ToolInputRewriteRegistration, FiberHandle) {
        let output = Arc::new(Mutex::new(None));
        let owner = self
            .context
            .plugin(
                CaptureRewriter,
                CaptureRewriterConfig {
                    config: codeagent_plugin_tool_runtime::ToolInputRewriterConfig {
                        scope,
                        priority,
                        rewriter,
                    },
                    output: output.clone(),
                },
            )
            .await
            .unwrap();
        let receipt = output.lock().unwrap().take().unwrap();
        (receipt, owner)
    }
    /// Install one rewriter producer on an existing context and return its
    /// exact registration receipt, keeping the owner alive for the caller.
    pub async fn rewriter_receipt(
        context: &Context,
        scope: ScopeKey,
        rewriter: ToolInputRewriter,
    ) -> (ToolInputRewriteRegistration, FiberHandle) {
        let output = Arc::new(Mutex::new(None));
        let owner = context
            .plugin(
                CaptureRewriter,
                CaptureRewriterConfig {
                    config: codeagent_plugin_tool_runtime::ToolInputRewriterConfig {
                        scope,
                        priority: 0,
                        rewriter,
                    },
                    output: output.clone(),
                },
            )
            .await
            .unwrap();
        let receipt = output.lock().unwrap().take().unwrap();
        (receipt, owner)
    }
    pub async fn retire_rewriters(&self) {
        let rewriters = std::mem::take(&mut *self.rewriters.lock().unwrap());
        for owner in rewriters {
            assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
        }
    }
    pub fn register(&self, definition: ToolDefinition) -> ToolRegistration {
        self.service
            .register(&self.authority.root_scope(), definition, options())
            .unwrap()
    }
    pub async fn ready(&self, call: ToolCall, context: ToolCallContext) -> ToolPreparedCall {
        match self.service.prepare(call, context).await.unwrap() {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => {
                panic!("preparation finished: {:?}", result.outcome())
            }
        }
    }
    pub async fn invoke(
        &self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> Arc<ToolInvocationResult> {
        match self.service.prepare(call, context).await.unwrap() {
            ToolPreparation::Ready(prepared) => self.service.invoke(prepared).await.unwrap(),
            ToolPreparation::Finished(result) => result,
        }
    }
}
pub fn name(value: &str) -> ToolName {
    ToolName::new(value).unwrap()
}
pub fn call(value: &str, arguments: Value) -> ToolCall {
    ToolCall {
        call_id: value.into(),
        name: name(value),
        arguments,
    }
}
pub fn options() -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("unrecognized/source").unwrap(),
    )
}
pub fn tool(value: &str, execute: ToolExecutor) -> ToolDefinition {
    ToolDefinition::new(
        name(value),
        "Arbitrary registered tool",
        json!({"type":"object"}),
        vec![],
        None,
        execute,
        text_descriptor(),
    )
    .unwrap()
}
pub fn echo() -> ToolExecutor {
    Arc::new(|execution| {
        Box::pin(async move {
            Ok(raw_text(
                execution.prepared().effective_arguments().to_string(),
            ))
        })
    })
}
pub async fn slots(host: &ToolRuntimeHost, expected: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while host.active_calls() != expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
pub async fn notifications(host: &ToolRuntimeHost, expected: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while host.active_notifications() != expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
pub struct Observers {
    pub progress: Vec<Listener<ToolProgressEvent>>,
    pub running: Vec<Listener<ToolRunningEvent>>,
    pub failures: Vec<Listener<ToolFailureEvent>>,
    pub results: Vec<Listener<ToolResultEvent>>,
}
impl Plugin for Observers {
    type Config = Self;
    type Input = Self;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.runtime-observers"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        for listener in &input.progress {
            context.on(listener.clone().options(ListenerOptions::global()))?;
        }
        for listener in &input.running {
            context.on(listener.clone().options(ListenerOptions::global()))?;
        }
        for listener in &input.results {
            context.on(listener.clone().options(ListenerOptions::global()))?;
        }
        for listener in &input.failures {
            context.on(listener.clone().options(ListenerOptions::global()))?;
        }
        Ok(())
    }
}
pub async fn observe(
    context: &Context,
    running: Vec<Listener<ToolRunningEvent>>,
    results: Vec<Listener<ToolResultEvent>>,
) -> FiberHandle {
    observe_all(context, running, vec![], results).await
}
pub async fn observe_all(
    context: &Context,
    running: Vec<Listener<ToolRunningEvent>>,
    failures: Vec<Listener<ToolFailureEvent>>,
    results: Vec<Listener<ToolResultEvent>>,
) -> FiberHandle {
    observe_progress(context, vec![], running, failures, results).await
}
pub async fn observe_progress(
    context: &Context,
    progress: Vec<Listener<ToolProgressEvent>>,
    running: Vec<Listener<ToolRunningEvent>>,
    failures: Vec<Listener<ToolFailureEvent>>,
    results: Vec<Listener<ToolResultEvent>>,
) -> FiberHandle {
    let config = Observers {
        progress,
        running,
        failures,
        results,
    };
    let plugin = Observers {
        progress: vec![],
        running: vec![],
        failures: vec![],
        results: vec![],
    };
    context
        .spawn(PreparedPlugin::prepare(plugin, config).unwrap())
        .await
        .unwrap()
}

/// Test sugar only: it preserves errors and gives the callback a readonly input,
/// not the former definition-level preparation interface.
pub fn transform(
    callback: Arc<dyn Fn(Value, Arc<ToolInputRewriteInput>) -> ToolInputFuture + Send + Sync>,
) -> ToolInputRewriter {
    Arc::new(move |input| callback(input.arguments().clone(), input))
}
#[derive(Clone)]
struct RewrittenToolConfig {
    scope: ScopeKey,
    definition: ToolDefinition,
    rewriter: ToolInputRewriter,
    output: Arc<Mutex<Option<ToolRegistration>>>,
}
struct RewrittenToolPlugin;
impl Plugin for RewrittenToolPlugin {
    type Config = RewrittenToolConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = codeagent_plugin_tool_runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.rewritten-tool"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let rewrite = config.rewriter.clone();
        let required = codeagent_plugin_tool_runtime::ToolInputRewriterPlugin::install_owned(
            context.clone(),
            &codeagent_plugin_tool_runtime::ToolInputRewriterConfig {
                scope: config.scope.clone(),
                priority: 0,
                rewriter: Arc::new(move |input| {
                    if input.is_required() {
                        rewrite(input)
                    } else {
                        Box::pin(async move { Ok(input.arguments().clone()) })
                    }
                }),
            },
        )
        .await?;
        let service = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let mut required_rewrites = config.definition.required_rewrites().to_vec();
        required_rewrites.push(required);
        let registration = service.register(
            &config.scope,
            config
                .definition
                .clone()
                .with_required_rewrites(required_rewrites),
            options(),
        )?;
        *config.output.lock().unwrap() = Some(registration.clone());
        context
            .defer("rewritten-test-definition", move || async move {
                match service.unregister(&registration) {
                    Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                    Err(error) => Err(error),
                }
            })
            .map_err(ResourceError::from)?;
        Ok(())
    }
}

#[derive(Clone)]
struct CaptureRewriterConfig {
    config: codeagent_plugin_tool_runtime::ToolInputRewriterConfig,
    output: Arc<Mutex<Option<ToolInputRewriteRegistration>>>,
}
struct CaptureRewriter;
impl Plugin for CaptureRewriter {
    type Config = CaptureRewriterConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = codeagent_plugin_tool_runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.capture-rewriter"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let receipt = codeagent_plugin_tool_runtime::ToolInputRewriterPlugin::install_owned(
            context,
            &config.config,
        )
        .await?;
        *config.output.lock().unwrap() = Some(receipt);
        Ok(())
    }
}
