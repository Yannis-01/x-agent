use cordis_rs::{
    Context, InjectSpec, InterceptedService, Plugin, PluginRunContext, PreparedPlugin,
    ResourceError, Runtime, Service, ServiceRef, UpdateDecision, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

struct Model;
impl Service for Model {
    const NAME: &'static str = "dependency-config.model";
}

#[derive(Clone)]
struct Layer {
    name: &'static str,
    limit: Option<u32>,
}

#[derive(Default, Debug, PartialEq)]
struct Config {
    order: Vec<&'static str>,
    limit: u32,
}
impl InterceptedService for Model {
    type Config = Config;
    type Intercept = Layer;
    fn merge(config: &mut Config, layer: &Layer) {
        config.order.push(layer.name);
        if let Some(limit) = layer.limit {
            config.limit = limit;
        }
    }
}

struct Consumer {
    optional: bool,
    seen: Arc<Mutex<Vec<Config>>>,
    references: Arc<Mutex<Vec<ServiceRef<Model>>>>,
    contexts: Arc<Mutex<Vec<Context>>>,
}
impl Consumer {
    fn new(optional: bool) -> Self {
        Self {
            optional,
            seen: Arc::default(),
            references: Arc::default(),
            contexts: Arc::default(),
        }
    }
}
impl Plugin for Consumer {
    type Config = Layer;
    type Input = Layer;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "configured-consumer"
    }
    fn prepare(&self, config: Layer) -> Result<Layer, Infallible> {
        Ok(config)
    }
    fn inject(&self, input: &Layer) -> InjectSpec {
        if self.optional {
            InjectSpec::none().optional_configured::<Model>(input.clone())
        } else {
            InjectSpec::none().require_configured::<Model>(input.clone())
        }
    }
    async fn apply(&self, scope: PluginRunContext, _: &Layer) -> Result<(), ResourceError> {
        self.seen.lock().unwrap().push(
            scope
                .resolve_intercept::<Model>(Config::default(), [])
                .unwrap(),
        );
        // Taking the service through an explicit Context must retain the same
        // consumer lifetime checks as taking it through PluginRunContext.
        if let Ok(reference) = scope.context().service_ref::<Model>() {
            self.references.lock().unwrap().push(reference);
        }
        self.contexts.lock().unwrap().push(scope.context().clone());
        scope.on_update_decision(|_| async { Ok::<_, Infallible>(UpdateDecision::Keep) })?;
        Ok(())
    }
}

async fn provider(context: &Context) -> cordis_rs::FiberHandle {
    context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("model", |scope: PluginRunContext, _: Arc<()>| async move {
                    scope.publish(Arc::new(Model))?;
                    Ok::<_, ResourceError>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn declared_config_is_per_consumer_and_merges_between_parent_and_local_layers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context().with_service_intercept::<Model>(Layer {
        name: "parent",
        limit: Some(3),
    });
    let owner = provider(&context).await;
    let first = Consumer::new(false);
    let first_seen = first.seen.clone();
    let first_contexts = first.contexts.clone();
    let first_refs = first.references.clone();
    let first = context
        .spawn(
            PreparedPlugin::prepare(
                first,
                Layer {
                    name: "first",
                    limit: Some(7),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let second = Consumer::new(false);
    let second_seen = second.seen.clone();
    let second = context
        .spawn(
            PreparedPlugin::prepare(
                second,
                Layer {
                    name: "second",
                    limit: Some(9),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        first_seen.lock().unwrap()[0],
        Config {
            order: vec!["parent", "first"],
            limit: 7
        }
    );
    assert_eq!(
        second_seen.lock().unwrap()[0],
        Config {
            order: vec!["parent", "second"],
            limit: 9
        }
    );
    let caller = first_contexts.lock().unwrap()[0].with_service_intercept::<Model>(Layer {
        name: "local",
        limit: None,
    });
    let result = caller
        .resolve_intercept::<Model>(
            Config {
                order: vec!["base"],
                limit: 0,
            },
            [Layer {
                name: "head",
                limit: Some(11),
            }],
        )
        .unwrap();
    assert_eq!(
        result,
        Config {
            order: vec!["base", "parent", "first", "local", "head"],
            limit: 11
        }
    );
    assert_eq!(
        context
            .resolve_intercept::<Model>(Config::default(), [])
            .unwrap()
            .order,
        ["parent"]
    );
    let reference = first_refs.lock().unwrap().pop().unwrap();
    first.dispose().await.unwrap();
    assert!(reference.call(|_, _| ()).is_err());
    assert!(reference.resolve_config(Config::default(), []).is_err());
    second.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn changed_dependency_configuration_restarts_even_when_update_control_requests_keep() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let owner = provider(&runtime.context()).await;
    let consumer = Consumer::new(false);
    let seen = consumer.seen.clone();
    let references = consumer.references.clone();
    let consumer = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                consumer,
                Layer {
                    name: "old",
                    limit: Some(1),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let old_generation = consumer.state().generation_id;
    let change = consumer
        .prepare_update::<Consumer>(Layer {
            name: "new",
            limit: Some(2),
        })
        .unwrap();
    consumer
        .update(change)
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    assert_ne!(consumer.state().generation_id, old_generation);
    assert_eq!(
        *seen.lock().unwrap(),
        [
            Config {
                order: vec!["old"],
                limit: 1
            },
            Config {
                order: vec!["new"],
                limit: 2
            },
        ]
    );
    assert!(references.lock().unwrap()[0].call(|_, _| ()).is_err());
    assert!(references.lock().unwrap()[1].call(|_, _| ()).is_ok());
    consumer.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn optional_configuration_survives_missing_service_and_reapplication_without_duplicate_layers()
 {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let consumer = Consumer::new(true);
    let seen = consumer.seen.clone();
    let consumer = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                consumer,
                Layer {
                    name: "optional",
                    limit: Some(5),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap()[0].order, ["optional"]);
    let owner = provider(&runtime.context()).await;
    consumer.settle().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(seen.lock().unwrap()[1].order, ["optional"]);
    consumer.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}
