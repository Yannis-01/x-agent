use cordis_rs::{
    InjectSpec, InterceptedService, InvocableService, PluginRunContext, PreparedPlugin, Runtime,
    Service, ServiceExtension, ServiceRef, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

struct Model;
impl Service for Model {
    const NAME: &'static str = "calls.model";
}
#[derive(Default)]
struct Config {
    name: String,
    limit: u32,
}
struct Layer {
    name: Option<String>,
    limit: Option<u32>,
}
impl InterceptedService for Model {
    type Config = Config;
    type Intercept = Layer;
    fn merge(config: &mut Config, layer: &Layer) {
        if let Some(name) = &layer.name {
            config.name = name.clone();
        }
        if let Some(limit) = layer.limit {
            config.limit = limit;
        }
    }
}

impl InvocableService for Model {
    type Args = u32;
    type Output = (u32, String);
    async fn invoke(&self, caller: cordis_rs::Context, value: u32) -> Self::Output {
        let config = caller
            .resolve_intercept::<Self>(Config::default(), [])
            .unwrap();
        (
            value + config.limit,
            caller.extension::<String>().unwrap().as_str().into(),
        )
    }
}
struct Offset(u32);
impl ServiceExtension<Model> for Offset {
    async fn invoke(&self, base: &Model, caller: cordis_rs::Context, value: u32) -> (u32, String) {
        base.invoke(caller, value + self.0).await
    }
}

#[tokio::test]
async fn bound_calls_carry_caller_metadata_and_merge_typed_intercepts_in_order() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider =
        FunctionPlugin::new("provider", |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.publish(Arc::new(Model)).unwrap();
            Ok::<_, Infallible>(())
        });
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    let captured = Arc::new(Mutex::new(None::<ServiceRef<Model>>));
    let export = captured.clone();
    let consumer = FunctionPlugin::new("consumer", move |ctx: PluginRunContext, _: Arc<()>| {
        let export = export.clone();
        async move {
            let child = ctx
                .with_extension(String::from("tenant-17"))
                .with_service_intercept::<Model>(Layer {
                    name: Some("child".into()),
                    limit: None,
                });
            let reference = child.service_ref::<Model>().unwrap();
            assert_eq!(
                reference.caller().fiber().unwrap().id(),
                ctx.fiber().unwrap().id()
            );
            let tenant = reference
                .call(|_, caller| caller.extension::<String>().unwrap())
                .unwrap();
            assert_eq!(&*tenant, "tenant-17");
            let config = reference
                .resolve_config(
                    Config::default(),
                    [Layer {
                        name: None,
                        limit: Some(9),
                    }],
                )
                .unwrap();
            assert_eq!(config.name, "child");
            assert_eq!(config.limit, 9);
            assert_eq!(
                reference
                    .call_async(|_, caller| async move { caller.extension::<String>().unwrap() })
                    .await
                    .unwrap()
                    .as_str(),
                "tenant-17"
            );
            *export.lock().unwrap() = Some(reference);
            Ok::<_, Infallible>(())
        }
    })
    .inject(InjectSpec::none().require::<Model>());
    let context = runtime.context().with_service_intercept::<Model>(Layer {
        name: Some("parent".into()),
        limit: Some(3),
    });
    let consumer = context
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    let reference = captured.lock().unwrap().take().unwrap();
    assert_eq!(reference.provider(), Some(provider.id()));
    assert_eq!(reference.invoke(2).await.unwrap(), (5, "tenant-17".into()));
    let extended = reference.extend(Offset(10));
    assert_eq!(extended.base().provider(), Some(provider.id()));
    assert_eq!(extended.extension().0, 10);
    assert_eq!(extended.invoke(2).await.unwrap(), (15, "tenant-17".into()));
    assert_eq!(
        extended
            .call(|_, overlay, caller| (overlay.0, caller.extension::<String>().unwrap()))
            .unwrap()
            .0,
        10
    );
    assert!(
        runtime
            .context()
            .resolve_intercept::<Model>(Config::default(), [])
            .unwrap()
            .name
            .is_empty()
    );
    consumer.dispose().await.unwrap();
    assert!(reference.call(|_, _| ()).is_err());
    assert!(reference.resolve_config(Config::default(), []).is_err());
    assert!(reference.invoke(2).await.is_err());
    assert!(extended.invoke(2).await.is_err());
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn checked_intercept_resolution_reports_wrong_type_instead_of_silently_dropping_it() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime
        .context()
        .with_intercept::<Model>(String::from("wrong"));
    let error = match context.resolve_intercept::<Model>(Config::default(), []) {
        Ok(_) => panic!("wrong type accepted"),
        Err(error) => error,
    };
    assert_eq!(error.service, Model::NAME);
    assert!(error.actual.contains("String"));
    assert!(error.expected.contains("Layer"));
}

#[tokio::test]
async fn staged_reference_can_nest_synchronous_and_asynchronous_lease_calls() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let plugin = FunctionPlugin::new(
        "nested-own-service",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.publish(Arc::new(Model)).unwrap();
            let reference = ctx.service_ref::<Model>().unwrap();
            let value = reference
                .call_async(|lease, _| async move { lease.call(|_| 17) })
                .await
                .unwrap();
            assert_eq!(value, 17);
            let value = reference
                .call_async(|lease, _| async move {
                    lease
                        .call_async(|_| async {
                            tokio::task::yield_now().await;
                            23
                        })
                        .await
                })
                .await
                .unwrap();
            assert_eq!(value, 23);
            Ok::<_, Infallible>(())
        },
    );
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(fiber.state().state, cordis_rs::FiberState::Active);
    fiber.dispose().await.unwrap();
}

async fn leased_model_provider() -> (Runtime, cordis_rs::FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider = FunctionPlugin::new(
        "lease-provider",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.publish(Arc::new(Model)).unwrap();
            Ok::<_, Infallible>(())
        },
    );
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    (runtime, fiber)
}

#[tokio::test]
async fn cloned_leases_can_cross_call_concurrently_without_a_false_wait_cycle() {
    let (runtime, provider) = leased_model_provider().await;
    let first = runtime.context().lease::<Model>().unwrap();
    let second = runtime.context().lease::<Model>().unwrap();
    let rendezvous = tokio::sync::Barrier::new(2);
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(
            first.call_async(|_| async {
                second
                    .call_async(|_| async {
                        rendezvous.wait().await;
                        1
                    })
                    .await
            }),
            second.call_async(|_| async {
                first
                    .call_async(|_| async {
                        rendezvous.wait().await;
                        2
                    })
                    .await
            })
        )
    })
    .await
    .unwrap();
    assert_eq!(result, (1, 2));
    drop((first, second));
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn retained_lease_can_finish_calls_after_its_provider_starts_retiring() {
    let (runtime, provider) = leased_model_provider().await;
    let lease = runtime.context().lease::<Model>().unwrap();
    let retiring = tokio::spawn(async move { provider.dispose().await.unwrap() });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while runtime.context().lookup_service::<Model>().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!retiring.is_finished());
    assert_eq!(lease.call(|_| 31), 31);
    assert_eq!(
        lease
            .call_async(|_| async {
                tokio::task::yield_now().await;
                37
            })
            .await,
        37
    );
    drop(lease);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), retiring)
            .await
            .unwrap()
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
}

#[tokio::test]
async fn lease_call_still_rejects_disposal_that_waits_for_its_own_pin() {
    let (runtime, provider) = leased_model_provider().await;
    let lease = runtime.context().lease::<Model>().unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        lease.call_async(|_| async { provider.dispose().await }),
    )
    .await
    .unwrap();
    assert!(
        matches!(result, Err(cordis_rs::LifecycleError::RecursiveWait)),
        "{result:?}"
    );
    drop(lease);
    tokio::time::timeout(std::time::Duration::from_secs(2), provider.dispose())
        .await
        .unwrap()
        .unwrap();
}
