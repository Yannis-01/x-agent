use cordis_rs::{
    Context, Event, EventRouting, Listener, ListenerOptions, PluginRunContext, Runtime,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Notice;
impl Event for Notice {
    const NAME: &'static str = "author.notice";
    type Args = ();
    type Output = ();
}
async fn owner(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let fiber = root
        .plugin(
            FunctionPlugin::new("author owner", move |ctx, _: Arc<()>| {
                *output.lock().unwrap() = Some(ctx);
                async { Ok::<_, Infallible>(()) }
            }),
            (),
        )
        .await
        .unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    (fiber, ctx)
}

#[tokio::test]
async fn default_broadcast_and_listener_options_keep_scope_once_and_prepend() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (a, ca) = owner(&root.with_child_event_scope()).await;
    let (b, cb) = owner(&root.with_child_event_scope()).await;
    let order = Arc::new(Mutex::new(Vec::new()));
    for (ctx, value) in [(&ca, 1), (&cb, 2)] {
        let output = order.clone();
        ctx.on::<Notice>(Listener::sync(move |_, ()| {
            output.lock().unwrap().push(value);
            Ok(())
        }))
        .unwrap();
    }
    let output = order.clone();
    ca.once::<Notice>(
        Listener::sync(move |_, ()| {
            output.lock().unwrap().push(0);
            Ok(())
        })
        .options(ListenerOptions::scoped().prepend()),
    )
    .unwrap();
    root.emit::<Notice>(()).unwrap();
    assert_eq!(*order.lock().unwrap(), [0, 1, 2]);
    order.lock().unwrap().clear();
    root.emit::<Notice>(()).unwrap();
    assert_eq!(*order.lock().unwrap(), [1, 2]);
    order.lock().unwrap().clear();
    let targeted =
        root.with_event_routing(EventRouting::TargetAndAncestors(ca.event_scope().clone()));
    targeted.parallel::<Notice>(()).await.unwrap();
    assert_eq!(*order.lock().unwrap(), [1]);
    order.lock().unwrap().clear();
    root.emit::<Notice>(()).unwrap();
    assert_eq!(*order.lock().unwrap(), [1, 2]);
    a.dispose().await.unwrap();
    b.dispose().await.unwrap();
}

#[tokio::test]
async fn routed_plugin_views_keep_their_owner_and_weak_caller_metadata() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let derived = ctx
        .with_event_routing(EventRouting::GlobalOnly)
        .extend(17u32);
    let hits = Arc::new(AtomicUsize::new(0));
    let output = hits.clone();
    derived
        .on::<Notice>(
            Listener::sync(move |callback, ()| {
                assert_eq!(
                    *callback
                        .registration_context()
                        .unwrap()
                        .extension::<u32>()
                        .unwrap(),
                    17
                );
                output.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    derived.emit::<Notice>(()).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
    root.emit::<Notice>(()).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(
        derived
            .on::<Notice>(Listener::sync(|_, ()| Ok(())))
            .is_err()
    );
}

#[tokio::test]
async fn anonymous_and_named_effects_keep_cleanup_and_immediate_async_setup() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let cleaned = Arc::new(AtomicUsize::new(0));
    let output = cleaned.clone();
    let anonymous = ctx
        .effect(move |_| {
            Ok::<_, Infallible>(move || async move {
                output.fetch_add(1, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
        })
        .unwrap();
    let started = Arc::new(AtomicUsize::new(0));
    let output = started.clone();
    let cleanup = cleaned.clone();
    let wait = ctx.effect_async_named("connection", move |_| {
        output.fetch_add(1, Ordering::SeqCst);
        async {
            Ok::<_, Infallible>(move || async move {
                cleanup.fetch_add(10, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
        }
    });
    assert_eq!(started.load(Ordering::SeqCst), 1);
    drop(wait);
    anonymous.close().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 11);
}

#[tokio::test]
async fn root_inject_keeps_the_retired_facades_independent_dependency_scope() {
    struct Gate;
    impl cordis_rs::Service for Gate {
        const NAME: &'static str = "author.gate";
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let hits = Arc::new(AtomicUsize::new(0));
    let output = hits.clone();
    let waiting = root
        .inject(
            "root injection",
            cordis_rs::InjectSpec::none().require::<Gate>(),
            move |ctx| {
                let output = output.clone();
                async move {
                    ctx.get::<Gate>()?.call(|_, _| {
                        output.fetch_add(1, Ordering::SeqCst);
                    })?;
                    Ok::<_, cordis_rs::ServiceLookupError>(())
                }
            },
        )
        .await
        .unwrap();
    assert_eq!(waiting.state().state, cordis_rs::FiberState::Pending);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let (provider, ctx) = owner(&root).await;
    ctx.provide(Arc::new(Gate)).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut state = waiting.state();
        while state.state != cordis_rs::FiberState::Active {
            state = waiting.wait_state(state.revision).await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(waiting.parent_context().fiber().is_none());
    waiting.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

struct Configurable {
    inputs: Arc<Mutex<Vec<u32>>>,
}
impl cordis_rs::Plugin for Configurable {
    type Config = u32;
    type Input = u32;
    type PrepareError = std::io::Error;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "author.configurable"
    }
    fn prepare(&self, value: u32) -> Result<u32, Self::PrepareError> {
        if value == 0 {
            Err(std::io::Error::other("zero is invalid"))
        } else {
            Ok(value)
        }
    }
    fn config_protocol(&self) -> Option<cordis_rs::ConfigProtocol<Self>> {
        Some(
            cordis_rs::ConfigProtocol::new(
                |plugin: &Self, raw| {
                    plugin
                        .prepare(
                            *raw.get::<u32>()
                                .ok_or(cordis_rs::ConfigError::Unsupported)?,
                        )
                        .map_err(|error| cordis_rs::ConfigError::Message(error.to_string()))
                },
                |input| {
                    Ok(cordis_rs::ConfigValue::from_shared(input.clone()).with_projection(*input))
                },
            )
            .with_metadata(cordis_rs::ConfigValue::new("positive integer")),
        )
    }
    async fn apply(&self, ctx: PluginRunContext, input: &u32) -> Result<(), Infallible> {
        self.inputs.lock().unwrap().push(*input);
        ctx.on_update_decision(|_| async { Ok::<_, Infallible>(cordis_rs::UpdateDecision::Keep) })
            .unwrap();
        Ok(())
    }
}

#[tokio::test]
async fn plugin_keeps_declared_configuration_protocol_and_rejects_invalid_input_before_admission() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let inputs = Arc::new(Mutex::new(Vec::new()));
    assert!(
        root.plugin(
            Configurable {
                inputs: inputs.clone()
            },
            0
        )
        .await
        .is_err()
    );
    assert!(root.registry().is_empty());
    let fiber = root
        .plugin(
            Configurable {
                inputs: inputs.clone(),
            },
            1,
        )
        .await
        .unwrap();
    assert_eq!(
        *fiber.config_metadata().unwrap().get::<&str>().unwrap(),
        "positive integer"
    );
    let original = fiber.effective_config().unwrap();
    assert_eq!(*original.get::<u32>().unwrap(), 1);
    assert_eq!(
        *fiber
            .resolve_config(cordis_rs::ConfigValue::new(7u32))
            .unwrap()
            .get::<u32>()
            .unwrap(),
        7
    );
    assert!(original.same_object(&fiber.effective_config().unwrap()));
    assert_eq!(*inputs.lock().unwrap(), [1]);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn raw_update_starts_without_await_and_preserves_keep_and_preparation_errors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let fiber = root
        .plugin(
            Configurable {
                inputs: inputs.clone(),
            },
            1,
        )
        .await
        .unwrap();
    let before = fiber.state();
    drop(fiber.update::<Configurable>(2));
    let after = fiber.ready().await.unwrap();
    assert_eq!(after.config_revision, before.config_revision + 1);
    assert_eq!(after.generation_id, before.generation_id);
    assert_eq!(*fiber.effective_config().unwrap().get::<u32>().unwrap(), 2);
    assert_eq!(*inputs.lock().unwrap(), [1]);
    let invalid = fiber.update::<Configurable>(0).await.unwrap_err();
    assert!(matches!(
        invalid,
        cordis_rs::ConfigUpdateError::Preparation(cordis_rs::UpdatePreparationError::Preparation(
            cordis_rs::PreparationError::Configuration(_)
        ))
    ));
    assert_eq!(fiber.state().config_revision, after.config_revision);
    fiber.dispose().await.unwrap();
}
