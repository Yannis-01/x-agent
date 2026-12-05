//! `session-meta-title` 适配器的单元测试：模型目录在插件激活时经 `ctx.get::<LlmRuntime>()`
//! 解析。
//!
//! 用真实的 Cordis 运行时：一个插件发布 `LlmRuntime`，另一个像标题插件一样声明可选依赖的
//! 插件在激活时解析。断言解析到的是当前发布的那一份、目录缺席时为 `None`；并固定下述框架
//! 行为——目录稍后发布、发布方退役或重新发布时依赖方会被重启，新代次解析到当时的目录。
//! 标题插件因此只需在激活时解析一次。

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use cordis_plugin_sdk::{
    Context, FiberHandle, InjectSpec, PluginRunContext, ResourceError, Runtime, sdk::FunctionPlugin,
};
use core_contracts::ModelRef;
use model_access_contracts::{ModelSelectionCatalog, services::LlmRuntime};
use tokio::runtime::Handle;

use super::catalog_snapshot;

/// 发布插件收到的配置：包一层，同一份 `Arc<LlmRuntime>` 才能既交给插件又留在测试里比对。
struct Catalog(Arc<LlmRuntime>);

/// 没有任何接入的模型目录；`marker` 是接入 ID，用来区分不同的目录。
fn catalog(marker: &str) -> Arc<LlmRuntime> {
    Arc::new(LlmRuntime::new(
        ModelRef {
            provider_id: marker.into(),
            model_id: "model".into(),
        },
        Vec::new(),
        Default::default(),
    ))
}

/// 发布一份模型目录，返回持有发布的插件句柄。
async fn publish(runtime: &Runtime, catalog: Arc<LlmRuntime>) -> FiberHandle {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.model-catalog",
                |ctx: PluginRunContext, catalog: Arc<Catalog>| async move {
                    ctx.provide(Arc::clone(&catalog.0))?;
                    Ok::<_, ResourceError>(())
                },
            )
            .inject(InjectSpec::none()),
            Catalog(catalog),
        )
        .await
        .unwrap()
}

/// 依赖方每次激活拿到的上下文。
type Activations = Arc<Mutex<Vec<Context>>>;

/// 挂一个像标题插件一样声明了可选 `LlmRuntime` 依赖的空插件，记录它每次激活拿到的上下文。
async fn consumer(runtime: &Runtime, activations: &Activations) -> FiberHandle {
    let activations = activations.clone();
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.catalog-consumer",
                move |run: PluginRunContext, _: Arc<()>| {
                    activations.lock().unwrap().push(run.context().clone());
                    async { Ok::<_, Infallible>(()) }
                },
            )
            .inject(InjectSpec::none().optional::<LlmRuntime>()),
            (),
        )
        .await
        .unwrap()
}

/// 依赖方最近一次激活时解析到的目录；`None` 表示没有解析到目录。
fn resolved(activations: &Activations) -> Option<Arc<LlmRuntime>> {
    let contexts = activations.lock().unwrap();
    catalog_snapshot(contexts.last()?)
}

#[tokio::test]
async fn catalog_snapshot_resolves_the_published_catalog() {
    let runtime = Runtime::new(Handle::current());
    let published = catalog("published");
    let _publisher = publish(&runtime, published.clone()).await;
    let activations: Activations = Default::default();
    let _consumer = consumer(&runtime, &activations).await;

    let resolved = resolved(&activations);

    assert!(
        resolved.is_some_and(|catalog| Arc::ptr_eq(&catalog, &published)),
        "应解析到当前发布的目录"
    );
}

#[tokio::test]
async fn catalog_snapshot_is_none_without_a_published_catalog() {
    let runtime = Runtime::new(Handle::current());
    let activations: Activations = Default::default();
    let _consumer = consumer(&runtime, &activations).await;

    assert!(resolved(&activations).is_none());
}

/// 目录稍后才发布、发布方退役、重新发布时，依赖方都会被重启并在新代次里解析到当时的目录。
#[tokio::test]
async fn a_late_or_replaced_catalog_is_resolved_by_restarting_the_consumer() {
    let runtime = Runtime::new(Handle::current());
    let activations: Activations = Default::default();
    let _consumer = consumer(&runtime, &activations).await;
    let marker = |activations: &Activations| {
        resolved(activations).map(|catalog| catalog.deployment_default().provider_id.clone())
    };
    assert_eq!(marker(&activations), None);

    let publisher = publish(&runtime, catalog("first")).await;
    assert_eq!(
        marker(&activations).as_deref(),
        Some("first"),
        "目录稍后发布时，依赖方应被重启并解析到它"
    );

    publisher.dispose().await.unwrap();
    assert_eq!(
        marker(&activations),
        None,
        "发布方退役后，依赖方应回到目录缺席"
    );

    let _publisher = publish(&runtime, catalog("second")).await;
    assert_eq!(
        marker(&activations).as_deref(),
        Some("second"),
        "目录重新发布时，依赖方应解析到新的目录"
    );
}
