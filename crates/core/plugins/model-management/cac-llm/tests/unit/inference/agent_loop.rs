//! 走真实 Cordis 事件与推理入口，从适配器读取最终收到的推理参数。
use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentIdentity, AgentPresenter, AgentPresenterEffort, AgentState, AgentStatus,
    LoopOutcome, LoopStatus, ModelRef as AgentModel, Prompt, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{Context, Event, InjectSpec, PreparedPlugin, Runtime};
use core_runtime_services::llm::LlmRuntimeService;
use model_access_contracts::inference::EffortValue;
use std::sync::Mutex;

#[path = "output_recovery.rs"]
mod output_recovery;

#[derive(Default)]
struct Recorder(Mutex<Vec<Option<String>>>);

impl ModelAdapter for Recorder {
    fn model_capabilities(&self) -> ModelCapabilities {
        ModelCapabilities {
            context_window: Some(8192),
            ..Default::default()
        }
    }

    fn protocol_profile(&self) -> Option<&str> {
        Some("openai-responses")
    }

    fn stream<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelChunkStream<'a> {
        self.0
            .lock()
            .unwrap()
            .push(RequestOverrides::current().reasoning_effort);
        Box::pin(futures_util::stream::iter([ModelChunk::Finish(Ok(
            core_contracts::ModelReply {
                action: ModelAction::Final("answer".into()),
                usage: ModelUsage::default(),
            },
        ))]))
    }
}

fn model(id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some("test".into()),
        model_id: id.into(),
    }
}

async fn mount(host: &Context) -> Arc<Recorder> {
    let recorder = Arc::new(Recorder::default());
    let adapter: Arc<dyn ModelAdapter> = recorder.clone();
    let catalog = Arc::new(crate::model_catalog(
        model("session"),
        vec![ModelProviderInfo {
            id: "test".into(),
            name: "test".into(),
            models: vec!["session".into(), "agent".into()],
            default_model: "session".into(),
        }],
        BTreeMap::from([
            (model("session"), adapter.clone()),
            (model("agent"), adapter),
        ]),
    ));
    host.inject("test.agent-loop-catalog", InjectSpec::none(), move |ctx| {
        let catalog = catalog.clone();
        async move {
            ctx.provide(catalog)?;
            ctx.provide(Arc::new(ModelSelector::new(SessionSelectorFixture {
                current: Ok(model("session")),
                initial: Err(ModelSelectionError::Unavailable),
            })))?;
            Ok::<_, cordis_plugin_sdk::ResourceError>(())
        }
    })
    .await
    .unwrap();
    host.spawn(PreparedPlugin::prepare(crate::LlmRuntimePlugin, ()).unwrap())
        .await
        .unwrap();
    recorder
}

fn identity(instance: &str) -> AgentIdentity {
    AgentIdentity {
        runtime_id: "runtime".into(),
        session_id: "s".into(),
        main_session_id: "s".into(),
        agent_instance_id: instance.into(),
        ..Default::default()
    }
}

async fn start(host: &Context, id: &str, presenter: AgentPresenter) {
    let event = ev::AgentLoopStart {
        session_id: "s".into(),
        submission_id: id.into(),
        agent_context: AgentContext {
            identity: identity(id),
            presenter,
            ..Default::default()
        },
    };
    host.parallel::<ev::AgentLoopStartEvent>(ev::EventEnvelope::new(
        "start",
        ev::AgentLoopStartEvent::NAME,
        "2026-12-15T00:00:00Z",
        event,
    ))
    .await
    .unwrap();
}

async fn prompt(host: &Context, id: &str, run: &str) {
    let args = ev::LoopPromptArgs {
        session_id: "s".into(),
        submission_id: id.into(),
        run_id: run.into(),
        origin: Default::default(),
        prompt: Prompt::text("keep"),
    };
    let output = host
        .waterfall::<ev::LoopPromptWaterfall, _, _>(args, |args| async move {
            Ok(ev::LoopPromptOutput::Continue {
                prompt: args.prompt,
            })
        })
        .await
        .unwrap();
    assert_eq!(
        output,
        ev::LoopPromptOutput::Continue {
            prompt: Prompt::text("keep")
        }
    );
}

fn complete(host: &Context, id: &str, run: &str, aborted: bool) {
    let event = ev::AgentCompleted {
        identity: identity(id),
        run_id: run.into(),
        outcome: if aborted {
            LoopOutcome::Interrupted
        } else {
            LoopOutcome::Completed
        },
        abort_requested: aborted,
        stop_reason: None,
        errors: vec![],
        instance_error: None,
        agent_state: AgentState {
            status: VisibilityStatus::Idle,
            loop_status: LoopStatus::Idle,
            agent_status: AgentStatus::Idle,
        },
        usage: Default::default(),
        input_origin: Default::default(),
    };
    host.emit::<ev::AgentCompletedEvent>(ev::EventEnvelope::new(
        "end",
        ev::AgentCompletedEvent::NAME,
        "2026-12-15T00:00:01Z",
        event,
    ))
    .unwrap();
}

fn invocation(run: &str) -> CallContext {
    let mut context = CallContext::new(
        "request".into(),
        run.into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    context.session_id = Some("s".into());
    context
}

async fn send(
    host: &Context,
    context: CallContext,
    options: Option<PrepareCallOptions>,
) -> ModelRef {
    host.get::<LlmRuntimeService>()
        .unwrap()
        .call_async(|service, _| async move {
            let bound = service.bind(context.clone(), None).unwrap();
            let target = options.as_ref().and_then(|options| options.target.clone());
            let window = SessionModelFallback::Initial
                .scope(&context, bound.model_context_window(target))
                .await
                .unwrap();
            let prepared = SessionModelFallback::Initial
                .scope(&context, bound.prepare_call(options, None))
                .await
                .unwrap();
            let selected = prepared.model_info.model.clone();
            assert_eq!(window.model, selected);
            let chunks = prepared.stream(call(1)).collect::<Vec<_>>().await;
            assert!(
                matches!(chunks.last(), Some(Chunk::Finish(Ok(_)))),
                "{chunks:?}"
            );
            selected
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn inherited_model_keeps_effort_across_turns_without_touching_other_calls() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let recorder = mount(&host).await;
    start(
        &host,
        "one",
        AgentPresenter {
            effort: Some(AgentPresenterEffort::Name("high".into())),
            ..Default::default()
        },
    )
    .await;
    start(
        &host,
        "two",
        AgentPresenter {
            model: Some(AgentModel::new("test", "agent")),
            effort: Some(AgentPresenterEffort::Level(3)),
            ..Default::default()
        },
    )
    .await;
    prompt(&host, "two", "b").await;
    prompt(&host, "one", "a").await;
    assert_eq!(send(&host, invocation("a"), None).await, model("session"));
    assert_eq!(send(&host, invocation("b"), None).await, model("agent"));
    assert_eq!(
        send(&host, invocation("compact"), None).await,
        model("session")
    );
    let mut explicit = invocation("other-trace");
    explicit.run_id = Some("a".into());
    assert_eq!(send(&host, explicit, None).await, model("session"));
    let mut controls = CallControls::default();
    controls.effort_value = Some(EffortValue("low".into()));
    let options = PrepareCallOptions {
        target: Some(ModelTargetOptions {
            route: Some("test".into()),
            model_id: Some("session".into()),
        }),
        controls: Some(controls),
    };
    assert_eq!(
        send(&host, invocation("b"), Some(options)).await,
        model("session")
    );
    complete(&host, "one", "a", false);
    assert_eq!(send(&host, invocation("a"), None).await, model("session"));
    assert_eq!(send(&host, invocation("b"), None).await, model("agent"));
    complete(&host, "two", "b", true);
    assert_eq!(send(&host, invocation("b"), None).await, model("session"));
    assert_eq!(
        *recorder.0.lock().unwrap(),
        [
            Some("high".into()),
            Some("3".into()),
            None,
            Some("high".into()),
            Some("low".into()),
            None,
            Some("3".into()),
            None,
        ]
    );
}

#[tokio::test]
async fn cancelling_before_prompt_drops_only_the_pending_instance() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let recorder = mount(&host).await;
    let mut agent = AgentModel::new("test", "agent");
    agent.reasoning_effort = Some("medium".into());
    let presenter = AgentPresenter {
        model: Some(agent),
        ..Default::default()
    };
    start(&host, "cancelled", presenter.clone()).await;
    start(&host, "other", presenter).await;
    complete(&host, "cancelled", "a", true);
    prompt(&host, "cancelled", "a").await;
    prompt(&host, "other", "b").await;
    assert_eq!(send(&host, invocation("a"), None).await, model("session"));
    assert_eq!(send(&host, invocation("b"), None).await, model("agent"));
    assert_eq!(*recorder.0.lock().unwrap(), [None, Some("medium".into())]);
}

#[tokio::test]
async fn agent_config_requires_matching_scope_session_and_run() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let recorder = mount(&host).await;
    let presenter = AgentPresenter {
        model: Some(AgentModel::new("test", "agent")),
        effort: Some(AgentPresenterEffort::Name("high".into())),
        ..Default::default()
    };
    start(&host, "one", presenter).await;
    prompt(&host, "one", "a").await;
    // 即使 trace 命中活跃 Run，调用作用域之外的请求也不能套用该 Run 的配置。
    let unscoped = host
        .get::<LlmRuntimeService>()
        .unwrap()
        .call_async(|service, _| async move {
            let bound = service.bind(invocation("a"), None).unwrap();
            bound
                .prepare_call(None, None)
                .await
                .unwrap()
                .model_info
                .model
        })
        .await
        .unwrap();
    assert_eq!(unscoped, model("session"));
    let mut other_session = invocation("a");
    other_session.session_id = Some("other".into());
    assert_eq!(send(&host, other_session, None).await, model("session"));
    let mut other_run = invocation("a");
    other_run.run_id = Some("b".into());
    assert_eq!(send(&host, other_run, None).await, model("session"));
    let mut controls = CallControls::default();
    controls.thinking = Some(ThinkingConfig::Disabled);
    let options = PrepareCallOptions {
        target: Some(ModelTargetOptions::default()),
        controls: Some(controls),
    };
    assert_eq!(
        send(&host, invocation("a"), Some(options)).await,
        model("agent")
    );
    assert_eq!(*recorder.0.lock().unwrap(), [None, None, None]);
}

#[tokio::test]
async fn disposal_releases_both_active_and_unmatched_submissions() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let recorder = mount(&host).await;
    for id in ["active", "pending"] {
        start(
            &host,
            id,
            AgentPresenter {
                model: Some(AgentModel::new("test", "agent")),
                ..Default::default()
            },
        )
        .await;
        if id == "active" {
            prompt(&host, id, id).await;
            assert_eq!(send(&host, invocation(id), None).await, model("agent"));
        }
        let event = ev::AgentLifecycle {
            identity: identity(id),
            run_id: None,
            agent_kind: None,
            agent_state: AgentState {
                status: VisibilityStatus::Idle,
                loop_status: LoopStatus::Idle,
                agent_status: AgentStatus::Disposed,
            },
        };
        host.emit::<ev::AgentDisposedEvent>(ev::EventEnvelope::new(
            "disposed",
            ev::AgentDisposedEvent::NAME,
            "2026-12-15T00:00:02Z",
            event,
        ))
        .unwrap();
        prompt(&host, id, id).await;
        assert_eq!(send(&host, invocation(id), None).await, model("session"));
    }
    assert_eq!(*recorder.0.lock().unwrap(), [None, None, None]);
}
