use cordis_rs::{
    ConfigError, ConfigNext, ConfigPhase, ConfigValue, Context, FiberHandle, InjectSpec,
    ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, Runtime, UpdateDecision,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

async fn owner(root: &Context) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("middleware", move |ctx: PluginRunContext, _: Arc<()>| {
                    *out.lock().unwrap() = Some(ctx);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let context = saved.lock().unwrap().take().unwrap();
    (fiber, context)
}

struct Target {
    veto: Arc<AtomicBool>,
    applications: Arc<Mutex<Vec<u32>>>,
}
impl Plugin for Target {
    type Config = u32;
    type Input = u32;
    type PrepareError = io::Error;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "config-target"
    }
    fn prepare(&self, value: u32) -> Result<u32, io::Error> {
        if value == 0 {
            Err(io::Error::other("zero"))
        } else {
            Ok(value)
        }
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, input: &u32) -> Result<(), Infallible> {
        self.applications.lock().unwrap().push(*input);
        let veto = self.veto.clone();
        ctx.on_update_decision(move |_| {
            let veto = veto.clone();
            async move {
                if veto.load(Ordering::SeqCst) {
                    Err(io::Error::other("veto"))
                } else {
                    Ok(UpdateDecision::Keep)
                }
            }
        })
        .unwrap();
        Ok(())
    }
}
fn target(veto: Arc<AtomicBool>, applications: Arc<Mutex<Vec<u32>>>) -> PreparedPlugin<Target> {
    PreparedPlugin::prepare(Target { veto, applications }, 1)
        .unwrap()
        .with_config_protocol(
            |plugin, raw| {
                plugin
                    .prepare(*raw.get::<u32>().ok_or(ConfigError::Unsupported)?)
                    .map_err(|e| ConfigError::Message(e.to_string()))
            },
            |input| Ok(ConfigValue::from_shared(input.clone()).with_projection(*input)),
        )
}

#[tokio::test]
async fn middleware_wraps_other_fibers_preserves_identity_and_rolls_back_vetoed_resources() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (host, ctx) = owner(&root).await;
    let cleaned = Arc::new(AtomicUsize::new(0));
    let shared = Arc::new(73_u32);
    let expected = shared.clone();
    let cleaned_out = cleaned.clone();
    ctx.on_config(ListenerOptions::global().prepend(), move |request, next| {
        let original = next.call()?;
        if original.get::<u32>().is_none() {
            return Ok(original);
        }
        if request.phase() != ConfigPhase::Preview {
            let cleaned = cleaned_out.clone();
            request
                .resources()?
                .defer("sync activation", move || async move {
                    cleaned.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
        }
        Ok(ConfigValue::from_shared(shared.clone()))
    })
    .unwrap();
    let veto = Arc::new(AtomicBool::new(false));
    let applied = Arc::new(Mutex::new(Vec::new()));
    let fiber = root
        .spawn(target(veto.clone(), applied.clone()))
        .await
        .unwrap();
    let effective = fiber.effective_config().unwrap();
    assert!(Arc::ptr_eq(&effective.get::<u32>().unwrap(), &expected));
    assert_eq!(*effective.projection::<u32>().unwrap(), 73);
    assert_eq!(*applied.lock().unwrap(), [73]);
    let preview = fiber.resolve_config(ConfigValue::new(4_u32)).unwrap();
    assert!(preview.same_object(&effective));
    assert_eq!(cleaned.load(Ordering::SeqCst), 0);
    veto.store(true, Ordering::SeqCst);
    let update = fiber.prepare_update::<Target>(2).unwrap();
    assert!(matches!(
        fiber.update_prepared(update).await.unwrap(),
        cordis_rs::UpdateOutcome::Vetoed(_)
    ));
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert!(fiber.effective_config().unwrap().same_object(&effective));
    fiber.restart().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
    assert_eq!(*applied.lock().unwrap(), [73, 73]);
    fiber.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 3);
    assert!(fiber.effective_config().is_err());
    host.dispose().await.unwrap();
}

#[tokio::test]
async fn shared_mutable_configuration_updates_the_running_plugin_without_reapplying() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (host, ctx) = owner(&root).await;
    let shared = Arc::new(Mutex::new(3_u32));
    let expected = shared.clone();
    // FunctionPlugin<C> prepares Arc<C>; preserve that exact input type too.
    let shared_value = ConfigValue::new(shared);
    let expected_value = shared_value.clone();
    ctx.on_config(ListenerOptions::global(), move |_, next| {
        let value = next.call()?;
        if value.get::<Arc<Mutex<u32>>>().is_some() {
            Ok(shared_value.clone())
        } else {
            Ok(value)
        }
    })
    .unwrap();
    let observed: Arc<Mutex<Option<Arc<Mutex<u32>>>>> = Arc::default();
    let out = observed.clone();
    let applications = Arc::new(AtomicUsize::new(0));
    let calls = applications.clone();
    let plugin = FunctionPlugin::new(
        "mutable-config",
        move |_: PluginRunContext, input: Arc<Mutex<u32>>| {
            calls.fetch_add(1, Ordering::SeqCst);
            *out.lock().unwrap() = Some(input);
            async { Ok::<_, Infallible>(()) }
        },
    );
    let fiber = root
        .spawn(PreparedPlugin::prepare(plugin, Mutex::new(1_u32)).unwrap())
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        observed.lock().unwrap().as_ref().unwrap(),
        &expected
    ));
    *expected.lock().unwrap() = 17;
    assert!(
        fiber
            .effective_config()
            .unwrap()
            .same_object(&expected_value)
    );
    assert_eq!(
        *observed.lock().unwrap().as_ref().unwrap().lock().unwrap(),
        17
    );
    assert_eq!(
        *fiber
            .effective_config()
            .unwrap()
            .get::<Arc<Mutex<u32>>>()
            .unwrap()
            .lock()
            .unwrap(),
        17
    );
    assert_eq!(applications.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
    host.dispose().await.unwrap();
}

#[tokio::test]
async fn resolution_is_one_shot_thread_bound_reentrant_safe_and_namespace_scoped() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let isolated = root
        .with_event_namespace(root.new_event_namespace())
        .unwrap();
    let (host, ctx) = owner(&isolated).await;
    let saved: Arc<Mutex<Option<ConfigNext>>> = Arc::default();
    let saved_out = saved.clone();
    ctx.on_config(ListenerOptions::global(), move |request, next| {
        if request.phase() == ConfigPhase::Preview {
            assert!(matches!(
                request.resources(),
                Err(ConfigError::PreviewEffects)
            ));
            assert!(matches!(
                request.target().resolve_config(ConfigValue::new(1_u32)),
                Err(ConfigError::Recursive(_))
            ));
            let thread_next = next.clone();
            assert!(matches!(
                std::thread::spawn(move || thread_next.call())
                    .join()
                    .unwrap(),
                Err(ConfigError::ForeignThread)
            ));
            *saved_out.lock().unwrap() = Some(next.clone());
            let value = next.call()?;
            assert!(matches!(next.call(), Err(ConfigError::ExpiredNext)));
            return Ok(value);
        }
        next.call()
    })
    .unwrap();
    let fiber = isolated
        .spawn(target(Arc::default(), Arc::default()))
        .await
        .unwrap();
    assert_eq!(
        *fiber
            .resolve_config(ConfigValue::new(9_u32))
            .unwrap()
            .get::<u32>()
            .unwrap(),
        9
    );
    assert!(matches!(
        saved.lock().unwrap().take().unwrap().call(),
        Err(ConfigError::ExpiredNext)
    ));
    assert!(fiber.resolve_config(ConfigValue::new(0_u32)).is_err());
    let other = root
        .spawn(target(Arc::default(), Arc::default()))
        .await
        .unwrap();
    assert_eq!(
        *other
            .resolve_config(ConfigValue::new(8_u32))
            .unwrap()
            .get::<u32>()
            .unwrap(),
        8
    );
    fiber.dispose().await.unwrap();
    other.dispose().await.unwrap();
    host.dispose().await.unwrap();
}

#[tokio::test]
async fn bad_values_and_panics_do_not_commit_or_leak_target_effects() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (host, ctx) = owner(&root).await;
    let fiber = root
        .spawn(target(Arc::default(), Arc::default()))
        .await
        .unwrap();
    let cleaned = Arc::new(AtomicUsize::new(0));
    let calls = cleaned.clone();
    let hook = ctx
        .on_config(ListenerOptions::global(), move |request, next| {
            if request.phase() == ConfigPhase::Update {
                let calls = calls.clone();
                request
                    .resources()?
                    .defer("failed candidate", move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                return Ok(ConfigValue::new("wrong type"));
            }
            next.call()
        })
        .unwrap();
    assert!(
        fiber
            .update_prepared(fiber.prepare_update::<Target>(2).unwrap())
            .await
            .is_err()
    );
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert_eq!(*fiber.effective_config().unwrap().get::<u32>().unwrap(), 1);
    hook.dispose().await.unwrap();
    let hook = ctx
        .on_config(ListenerOptions::global(), |request, next| {
            if request.phase() == ConfigPhase::Preview {
                panic!("middleware panic")
            }
            next.call()
        })
        .unwrap();
    assert!(fiber.resolve_config(ConfigValue::new(4_u32)).is_err());
    hook.dispose().await.unwrap();
    assert_eq!(
        *fiber
            .resolve_config(ConfigValue::new(4_u32))
            .unwrap()
            .get::<u32>()
            .unwrap(),
        4
    );
    fiber.dispose().await.unwrap();
    host.dispose().await.unwrap();
}

#[cfg(feature = "loader")]
#[tokio::test]
async fn generic_json_module_resolves_defaults_validates_and_projects_committed_input() {
    use cordis_rs::loader::{LiveLoader, LiveLocation, PluginModule};
    use serde_json::{Value, json};
    struct Defaults;
    impl Plugin for Defaults {
        type Config = Value;
        type Input = u32;
        type PrepareError = io::Error;
        type ApplyError = Infallible;
        fn name(&self) -> &str {
            "defaulted-module"
        }
        fn prepare(&self, raw: Value) -> Result<u32, io::Error> {
            let value = raw.get("limit").and_then(Value::as_u64).unwrap_or(12);
            if value == 0 {
                Err(io::Error::other("invalid limit"))
            } else {
                Ok(value as u32)
            }
        }
        fn inject(&self, _: &u32) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, _: PluginRunContext, _: &u32) -> Result<(), Infallible> {
            Ok(())
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (host, ctx) = owner(&runtime.context()).await;
    let loader = LiveLoader::owned(&ctx).unwrap();
    let schema = json!({"type":"object","properties":{"limit":{"default":12}}});
    let module =
        PluginModule::new_inspectable_with_metadata(|| Defaults, ConfigValue::new(schema.clone()));
    let entry = module
        .prepare(json!({"limit":5}))
        .unwrap()
        .install(&loader, LiveLocation::root(), "defaults".into(), true)
        .await
        .unwrap();
    let fiber = loader.fiber("defaults").unwrap();
    assert_eq!(
        *fiber.config_metadata().unwrap().get::<Value>().unwrap(),
        schema
    );
    let old = fiber.effective_config().unwrap();
    assert_eq!(*old.projection::<Value>().unwrap(), json!(5));
    let defaults = fiber.resolve_config(ConfigValue::new(json!({}))).unwrap();
    assert_eq!(*defaults.projection::<Value>().unwrap(), json!(12));
    assert!(
        fiber
            .resolve_config(ConfigValue::new(json!({"limit":0})))
            .is_err()
    );
    assert!(fiber.effective_config().unwrap().same_object(&old));
    module
        .update(&loader, "defaults", entry.revision, json!({"limit":9}))
        .await
        .unwrap();
    assert_eq!(
        *fiber
            .effective_config()
            .unwrap()
            .projection::<Value>()
            .unwrap(),
        json!(9)
    );
    assert_eq!(*old.projection::<Value>().unwrap(), json!(5));
    host.dispose().await.unwrap();
}

#[tokio::test]
async fn rewritten_configuration_rebinds_dependencies_and_pending_wakes_on_the_new_service() {
    struct Needed;
    impl cordis_rs::Service for Needed {
        const NAME: &'static str = "config.needed";
    }
    struct Dynamic;
    impl Plugin for Dynamic {
        type Config = bool;
        type Input = bool;
        type PrepareError = Infallible;
        type ApplyError = Infallible;
        fn name(&self) -> &str {
            "dynamic-config"
        }
        fn prepare(&self, raw: bool) -> Result<bool, Infallible> {
            Ok(raw)
        }
        fn inject(&self, enabled: &bool) -> InjectSpec {
            if *enabled {
                InjectSpec::none().require::<Needed>()
            } else {
                InjectSpec::none()
            }
        }
        async fn apply(&self, ctx: PluginRunContext, enabled: &bool) -> Result<(), Infallible> {
            assert!(*enabled);
            assert!(ctx.service_snapshot::<Needed>().is_ok());
            Ok(())
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (host, ctx) = owner(&root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let out = calls.clone();
    ctx.on_config(ListenerOptions::global(), move |_, next| {
        let value = next.call()?;
        if value.get::<bool>().is_some() {
            out.fetch_add(1, Ordering::SeqCst);
            Ok(ConfigValue::new(true))
        } else {
            Ok(value)
        }
    })
    .unwrap();
    let fiber = root
        .spawn(PreparedPlugin::prepare(Dynamic, false).unwrap())
        .await
        .unwrap();
    assert_eq!(fiber.state().state, cordis_rs::FiberState::Pending);
    let provider = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "needed-provider",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        ctx.provide(Arc::new(Needed)).unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let snapshot = fiber.state();
            if snapshot.state == cordis_rs::FiberState::Active {
                break;
            }
            fiber.wait_state(snapshot.revision).await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
    provider.dispose().await.unwrap();
    host.dispose().await.unwrap();
}
