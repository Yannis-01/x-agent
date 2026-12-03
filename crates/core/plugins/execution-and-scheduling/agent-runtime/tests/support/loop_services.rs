#![allow(dead_code)]

use codeagent_plugin_agent_runtime::plugin::LlmRuntimeService;
use context_management_contracts::{
    BoxFuture, SessionId,
    context::{
        ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData,
        NormalizedTokenUsage, RequestContext, ViewError, service::ContextService,
    },
    pending_deps::QuerySource,
    session::MessageRevision,
};
use cordis_plugin_sdk::{FiberHandle, InjectSpec, PluginRunContext, Runtime, sdk::FunctionPlugin};
use model_access_contracts::inference::*;
use std::{
    convert::Infallible,
    num::NonZeroU32,
    sync::{Arc, Mutex},
};

pub async fn publish_model(runtime: &Runtime, model: impl LlmRuntimeApi + 'static) {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.model-provider",
                |ctx: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                    ctx.provide(service).unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            LlmRuntimeService(Arc::new(model)),
        )
        .await
        .unwrap();
}

pub async fn model_context(model: impl LlmRuntimeApi + 'static) -> (Runtime, PluginRunContext) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&runtime, model).await;
    let (plugin_ctx, _) =
        loop_context(&runtime, InjectSpec::none().require::<LlmRuntimeService>()).await;
    (runtime, plugin_ctx)
}

pub async fn publish_context(runtime: &Runtime, context: TestContext) {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.context-provider",
                |ctx: PluginRunContext, service: Arc<ContextService>| async move {
                    ctx.provide(service).unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            ContextService {
                api: Box::new(context),
            },
        )
        .await
        .unwrap();
}

pub async fn loop_context(
    runtime: &Runtime,
    inject: InjectSpec,
) -> (PluginRunContext, FiberHandle) {
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    let fiber = runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.loop-consumer",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    send.lock().unwrap().take().unwrap().send(ctx).ok().unwrap();
                    async { Ok::<_, Infallible>(()) }
                },
            )
            .inject(inject),
            (),
        )
        .await
        .unwrap();
    (receive.await.unwrap(), fiber)
}

#[derive(Clone, Default)]
pub struct TestContext {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl TestContext {
    pub fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
}

impl ContextApi for TestContext {
    fn get_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async move {
            let mut events = self.events.lock().unwrap();
            let context = events
                .contains(&"create")
                .then(|| Arc::new(self.clone()) as ContextContext);
            events.push("get");
            Ok(context)
        })
    }

    fn create_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push("create");
            Ok(Arc::new(self.clone()) as ContextContext)
        })
    }

    fn delete_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }
}

impl ContextContextApi for TestContext {
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push("snapshot");
            Ok(RequestContext {
                session_id: session_id.clone(),
                revision: MessageRevision {
                    revision_id: "current".into(),
                },
                model,
                query_source,
                system: vec![SystemBlock {
                    text: "system from context".into(),
                    cache_control: None,
                }],
                messages: Vec::new(),
                tools: Vec::new(),
            })
        })
    }

    fn get_usage<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        unreachable!()
    }

    fn analyze_context<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }

    fn run_context_command<'a>(
        &'a self,
        _: &'a SessionId,
        _: ContextCommandArgs,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }
}

pub struct TestModel<F>(pub F);

impl<F> LlmRuntimeApi for TestModel<F>
where
    F: Fn(Option<PrepareCallOptions>) -> Result<PreparedCall, CoreError> + Send + Sync,
{
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        _: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async move { (self.0)(options) })
    }

    fn model_context_window(
        &self,
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        unreachable!()
    }

    fn register_codec(
        &self,
        _: ProtocolProfile,
        _: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        unreachable!()
    }
}

pub fn prepared(
    dispatch: impl FnOnce(AdapterCall) -> ChunkStream + Send + 'static,
) -> PreparedCall {
    PreparedCall::new(
        ModelInfo {
            model: ModelRef {
                provider_id: "provider".into(),
                model_id: "model".into(),
            },
            capabilities: Default::default(),
        },
        RetryHint {
            max_attempts: NonZeroU32::MIN,
        },
        None,
        dispatch,
    )
}

pub fn tool_block(id: &str, text: &str) -> ContentBlock {
    let operation = core_contracts::TextOperation::SaveArtifact;
    ContentBlock::ToolUse {
        id: id.into(),
        name: tool_execution_contracts::services::text_tool_name(operation).into(),
        input: serde_json::json!({ "text": text }),
        caller: None,
        cache_control: None,
    }
}

pub fn reply(content: Vec<ContentBlock>, input_tokens: u64) -> Chunk {
    Chunk::Finish(Ok(ModelReply {
        content,
        finish: StopReason::EndTurn,
        usage: ModelUsage {
            input_tokens,
            ..Default::default()
        },
    }))
}
