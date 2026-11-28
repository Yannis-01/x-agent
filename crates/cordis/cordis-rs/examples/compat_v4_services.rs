//! Shared service/configuration scenarios; the JS spelling is intentionally different.
use cordis_rs::{
    FiberState, InjectSpec, InterceptedService, PluginRunContext, PreparedPlugin, Runtime, Service,
    sdk::FunctionPlugin,
};
use serde_json::{Map, Value, json};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

struct Model {
    label: &'static str,
}
impl Service for Model {
    const NAME: &'static str = "oracleModel";
}
impl InterceptedService for Model {
    type Config = Map<String, Value>;
    type Intercept = Map<String, Value>;
    fn merge(config: &mut Self::Config, layer: &Self::Intercept) {
        config.extend(layer.clone());
    }
}
fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

async fn provider(context: &cordis_rs::Context, label: &'static str) -> cordis_rs::FiberHandle {
    context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "oracle-model",
                    move |scope: PluginRunContext, _: Arc<()>| async move {
                        scope.publish(Arc::new(Model { label })).unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let global = provider(&root, "global").await;
    let host = root.with_service_intercept::<Model>(map(json!({"prefix":"parent","limit":3})));
    let result = Arc::new(Mutex::new(Map::new()));
    let output = result.clone();
    let first = FunctionPlugin::new(
        "oracle-first",
        move |scope: PluginRunContext, _: Arc<()>| {
            let output = output.clone();
            async move {
                let settings = scope
                    .service_ref::<Model>()
                    .unwrap()
                    .resolve_config(
                        map(json!({"base":true,"prefix":"base","limit":1})),
                        [map(json!({"limit":9,"head":true}))],
                    )
                    .unwrap();
                output
                    .lock()
                    .unwrap()
                    .insert("config_declared_merge".into(), json!(settings));
                let local = scope.with_service_intercept::<Model>(map(json!({"prefix":"local"})));
                let settings = local
                    .service_ref::<Model>()
                    .unwrap()
                    .resolve_config(Map::new(), [])
                    .unwrap();
                output
                    .lock()
                    .unwrap()
                    .insert("config_local_override".into(), json!(settings));
                Ok::<_, Infallible>(())
            }
        },
    )
    .inject(
        InjectSpec::none()
            .require_configured::<Model>(map(json!({"prefix":"first","declared":true}))),
    );
    let first = host
        .spawn(PreparedPlugin::prepare(first, ()).unwrap())
        .await
        .unwrap();
    let output = result.clone();
    let second = FunctionPlugin::new(
        "oracle-second",
        move |scope: PluginRunContext, _: Arc<()>| {
            let output = output.clone();
            async move {
                let settings = scope
                    .service_ref::<Model>()
                    .unwrap()
                    .resolve_config(Map::new(), [])
                    .unwrap();
                output
                    .lock()
                    .unwrap()
                    .insert("config_second_consumer".into(), json!(settings));
                Ok::<_, Infallible>(())
            }
        },
    )
    .inject(
        InjectSpec::none().require_configured::<Model>(map(json!({"prefix":"second","limit":5}))),
    );
    let second = host
        .spawn(PreparedPlugin::prepare(second, ()).unwrap())
        .await
        .unwrap();
    result.lock().unwrap().insert(
        "config_host_unchanged".into(),
        json!(host.resolve_intercept::<Model>(Map::new(), []).unwrap()),
    );
    let realm = host.new_realm::<Model>();
    let isolated = host.with_realm::<Model>(realm).unwrap();
    let shared = host.with_realm::<Model>(realm).unwrap();
    let isolated_provider = provider(&isolated, "isolated").await;
    result.lock().unwrap().insert(
        "service_isolated_values".into(),
        json!([
            host.lookup_service::<Model>().unwrap().label,
            isolated.lookup_service::<Model>().unwrap().label,
        ]),
    );
    result.lock().unwrap().insert(
        "service_shared_realm".into(),
        json!(
            shared.lookup_service::<Model>().unwrap().label
                == isolated.lookup_service::<Model>().unwrap().label
        ),
    );
    first.dispose().await.unwrap();
    second.dispose().await.unwrap();
    isolated_provider.dispose().await.unwrap();
    global.dispose().await.unwrap();
    result.lock().unwrap().insert(
        "provider_removed".into(),
        json!(
            root.peek_service::<Model>(cordis_rs::ServiceVisibility::Published)
                .unwrap()
                .is_none()
        ),
    );
    let enabled = Arc::new(AtomicBool::new(true));
    let publication = Arc::new(Mutex::new(None));
    let (flag, output) = (enabled.clone(), publication.clone());
    let checked_provider = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "checked-model",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        let (flag, output) = (flag.clone(), output.clone());
                        async move {
                            let publication = scope
                                .publish_for(
                                    Some(Arc::new(Model { label: "checked" })),
                                    move |_, caller| {
                                        flag.load(Ordering::Acquire)
                                            && caller
                                                .resolve_intercept::<Model>(Map::new(), [])
                                                .unwrap()
                                                .get("allow")
                                                == Some(&Value::Bool(true))
                                    },
                                )
                                .unwrap();
                            *output.lock().unwrap() = Some(publication);
                            Ok::<_, Infallible>(())
                        }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let runs = Arc::new(Mutex::new([0usize, 0]));
    let mut consumers = Vec::new();
    for (index, allow) in [true, false].into_iter().enumerate() {
        let counts = runs.clone();
        let plugin = FunctionPlugin::new(
            "checked-consumer",
            move |_: PluginRunContext, _: Arc<()>| {
                counts.lock().unwrap()[index] += 1;
                async { Ok::<_, Infallible>(()) }
            },
        )
        .inject(InjectSpec::none().require_configured::<Model>(map(json!({"allow":allow}))));
        consumers.push(
            root.spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
                .await
                .unwrap(),
        );
    }
    result
        .lock()
        .unwrap()
        .insert("check_per_consumer".into(), json!(*runs.lock().unwrap()));
    let publication = publication.lock().unwrap().take().unwrap();
    enabled.store(false, Ordering::Release);
    publication.refresh().unwrap();
    let mut active = Vec::new();
    for consumer in &consumers {
        active.push(consumer.settle().await.unwrap().state == FiberState::Active);
    }
    result
        .lock()
        .unwrap()
        .insert("check_disabled".into(), json!(active));
    enabled.store(true, Ordering::Release);
    publication.refresh().unwrap();
    for consumer in &consumers {
        consumer.settle().await.unwrap();
    }
    result
        .lock()
        .unwrap()
        .insert("check_restored".into(), json!(*runs.lock().unwrap()));
    for consumer in consumers {
        consumer.dispose().await.unwrap();
    }
    checked_provider.dispose().await.unwrap();
    println!("{}", Value::Object(result.lock().unwrap().clone()));
}
