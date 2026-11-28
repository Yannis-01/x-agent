#![cfg(feature = "loader")]
#[path = "support/loader_sources.rs"]
mod support;

use cordis_rs::{
    InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service, loader::*, sdk::FunctionPlugin,
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use support::*;

#[test]
fn namespaced_relative_modules_keep_their_origin_when_moved_between_sources() {
    let directory = Directory::new();
    std::fs::create_dir(directory.0.join("nested")).unwrap();
    directory.module("entry.json", 1);
    directory.module("nested/entry.json", 2);
    let root = directory.0.join("root.json");
    write_tree(&directory.0.join("nested/child.json"), vec![]);
    let mut config = tree(vec![node("a", "worker::./entry.json", 1)]);
    config
        .include(ConfigInclude {
            id: "include".into(),
            file: "nested/child.json".into(),
            disabled: false,
        })
        .unwrap();
    config.save(&root).unwrap();
    let mut document = ConfigDocument::load(&root).unwrap();
    let catalog = ModuleCatalog::with_provider(Arc::new(Sources::new(&directory)));
    let before = catalog
        .resolve_sync(
            &document
                .module_request("a", "worker::./entry.json")
                .unwrap(),
        )
        .unwrap();
    let moved = document.move_entry("a", Some("include"), 0).unwrap();
    let expanded = document.tree().unwrap();
    let ConfigNode::Plugin { module, .. } = expanded.store(&moved).unwrap() else {
        unreachable!()
    };
    let after = catalog
        .resolve_sync(&document.module_request(&moved, module).unwrap())
        .unwrap();
    assert_eq!(
        before.key, after.key,
        "moving an entry must retain both namespace and original module identity"
    );
}

struct Policy(u64);
impl Service for Policy {
    const NAME: &'static str = "loader.review.policy";
}

#[tokio::test]
async fn service_refresh_during_initial_tree_apply_is_not_lost() {
    initial_tree_apply_observes_service_change(true).await;
}

#[tokio::test]
async fn service_value_change_during_initial_tree_apply_is_not_lost() {
    initial_tree_apply_observes_service_change(false).await;
}

async fn initial_tree_apply_observes_service_change(refresh: bool) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let publication = Arc::new(Mutex::new(None));
    let export = publication.clone();
    let provider = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("review-policy", move |ctx: PluginRunContext, _: Arc<()>| {
                    let export = export.clone();
                    async move {
                        *export.lock().unwrap() = Some(ctx.publish(Arc::new(Policy(2))).unwrap());
                        Ok::<_, std::io::Error>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let first = Arc::new(AtomicBool::new(true));
    let catalog = ModuleCatalog::default();
    catalog
        .register(
            "slow",
            ModuleExports {
                default: Some(PluginModule::new({
                    let entered = entered.clone();
                    let release = release.clone();
                    move || {
                        let entered = entered.clone();
                        let release = release.clone();
                        let first = first.clone();
                        FunctionPlugin::new(
                            "slow-review-entry",
                            move |_: PluginRunContext, _: Arc<u64>| {
                                let entered = entered.clone();
                                let release = release.clone();
                                let first = first.clone();
                                async move {
                                    if first.swap(false, Ordering::SeqCst) {
                                        entered.notify_one();
                                        release.notified().await;
                                    }
                                    Ok::<_, std::io::Error>(())
                                }
                            },
                        )
                    }
                })),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    let context = runtime.context();
    let configured = tokio::spawn(async move {
        context.spawn(PreparedPlugin::prepare(ConfigTreePlugin::new(catalog, InjectSpec::none().require::<Policy>(), |ctx, input| {
            assert!(matches!(input.store("a"), Some(ConfigNode::Plugin { config, .. }) if config == &json!(1)));
            let value = ctx.service_ref::<Policy>()
                .map_err(|error| ConfigTreeError::Invalid(error.to_string()))?
                .call(|policy, _| policy.0)
                .map_err(|error| ConfigTreeError::Invalid(error.to_string()))?;
            let mut candidate = input.clone();
            candidate.replace("a", node("a", "slow", value))?;
            Ok(candidate)
        }), tree(vec![node("a", "slow", 1)])).unwrap()).await.unwrap()
    });
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    let mut control = publication.lock().unwrap().take().unwrap();
    control.set(Some(Arc::new(Policy(8)))).unwrap();
    if refresh {
        control.refresh().unwrap();
    }
    // The refresh is issued while the initial child's apply is suspended.
    tokio::task::yield_now().await;
    release.notify_one();
    let configured = configured.await.unwrap();
    let loader = runtime.context().lookup_service::<TreeLoader>().unwrap();
    tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            loader.settle().await.unwrap();
            if matches!(loader.store("a").map(|entry| entry.options), Some(ConfigNode::Plugin { config, .. }) if config == json!(8)) { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("a same-publication refresh during initialization must be reconciled");
    configured.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}
