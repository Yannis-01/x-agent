#![cfg(feature = "loader")]
use cordis_rs::{
    FiberState, PluginRunContext, PreparedPlugin, Runtime,
    loader::{ConfigNode, ConfigTree, ModuleCatalog, ModuleExports, PluginModule},
    sdk::FunctionPlugin,
};
use serde_json::json;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

fn module(seen: Arc<Mutex<Vec<u32>>>) -> PluginModule {
    PluginModule::new(move || {
        let seen = seen.clone();
        FunctionPlugin::new("configured", move |_, input: Arc<u32>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(*input);
                Ok::<_, Infallible>(())
            }
        })
        .validate(|value| {
            if value == 0 {
                Err(std::io::Error::other("zero rejected"))
            } else {
                Ok(value)
            }
        })
    })
}
fn plugin(id: &str, config: u32, disabled: bool) -> ConfigNode {
    ConfigNode::Plugin {
        id: id.into(),
        module: "counter".into(),
        config: json!(config),
        disabled,
    }
}

#[tokio::test]
async fn named_modules_config_groups_updates_and_parent_cleanup_work_together() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let modules = ModuleCatalog::default();
    modules
        .register(
            "counter",
            ModuleExports {
                default: Some(module(seen.clone())),
                ..Default::default()
            },
            true,
        )
        .unwrap();
    modules.alias("alias", "counter").unwrap();
    assert!(Arc::ptr_eq(
        &modules.import("counter").unwrap(),
        &modules.import("alias").unwrap()
    ));
    assert_eq!(modules.builtins(), vec!["alias", "counter"]);
    assert!(modules.import("missing").is_err());
    assert!(ModuleExports::default().unwrap_exports().is_err());
    assert!(
        modules
            .register("counter", ModuleExports::default(), false)
            .is_err()
    );
    let mut tree = ConfigTree::default();
    tree.create(
        None,
        0,
        ConfigNode::Group {
            id: "group".into(),
            disabled: true,
            children: vec![plugin("saved", 2, false)],
        },
    )
    .unwrap();
    tree.create(None, usize::MAX, plugin("active", 3, false))
        .unwrap();
    let modules_for_owner = modules.clone();
    let tree_for_owner = tree.clone();
    let owner = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("tree-owner", move |ctx: PluginRunContext, _: Arc<()>| {
                    let modules = modules_for_owner.clone();
                    let tree = tree_for_owner.clone();
                    async move {
                        let live = tree
                            .apply(&ctx, &modules)
                            .await
                            .map_err(std::io::Error::other)?;
                        ctx.provide(Arc::new(live)).map_err(std::io::Error::other)?;
                        Ok::<_, std::io::Error>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(owner.state().state, FiberState::Active);
    let live = runtime.context().loader().unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![3]);
    assert!(live.get("saved").unwrap().fiber.is_none());
    let exports = modules.import("counter").unwrap().unwrap_exports().unwrap();
    let before = live.get("saved").unwrap();
    assert!(
        exports
            .update(&live, "saved", before.revision, json!(0))
            .await
            .is_err()
    );
    assert_eq!(**live.config::<FunctionPlugin<u32>>("saved").unwrap(), 2);
    exports
        .update(&live, "saved", before.revision, json!(9))
        .await
        .unwrap();
    let group = live.get_group("group").unwrap();
    let outcome = live
        .set_group_enabled("group", group.revision, true)
        .await
        .unwrap();
    assert!(outcome.entries.iter().all(|entry| entry.error.is_none()));
    assert_eq!(*seen.lock().unwrap(), vec![3, 9]);
    owner.dispose().await.unwrap();
    assert!(live.entries().is_empty());
}

#[test]
fn persistence_preserves_raw_inputs_order_and_rejects_invalid_edits() {
    let mut tree = ConfigTree::default();
    tree.create(None, 0, plugin("first", 1, true)).unwrap();
    tree.create(
        None,
        0,
        ConfigNode::Group {
            id: "group".into(),
            disabled: false,
            children: vec![plugin("child", 2, false)],
        },
    )
    .unwrap();
    let before = tree.clone();
    assert!(tree.create(None, 0, plugin("child", 3, false)).is_err());
    assert_eq!(tree, before);
    assert!(
        tree.create(Some("first"), 0, plugin("other", 3, false))
            .is_err()
    );
    let path = std::env::temp_dir().join(format!("cordis-config-tree-{}.json", std::process::id()));
    tree.save(&path).unwrap();
    assert_eq!(ConfigTree::load(&path).unwrap(), tree);
    tree.replace("child", plugin("child", 8, true)).unwrap();
    tree.save(&path).unwrap();
    assert_eq!(
        ConfigTree::load(&path).unwrap().store("child"),
        tree.store("child")
    );
    tree.remove("group").unwrap();
    assert!(tree.store("child").is_none());
    std::fs::write(&path, br#"{"version":2,"root":[]}"#).unwrap();
    assert!(ConfigTree::load(&path).is_err());
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn invalid_module_or_configuration_prevents_any_partial_tree_install() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let modules = ModuleCatalog::default();
    modules
        .register(
            "counter",
            ModuleExports {
                default: Some(module(seen.clone())),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    let owner = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("preflight", move |ctx: PluginRunContext, _: Arc<()>| {
                    let modules = modules.clone();
                    async move {
                        let mut tree = ConfigTree::default();
                        tree.create(None, 0, plugin("good", 2, false)).unwrap();
                        tree.create(None, 1, plugin("bad", 0, false)).unwrap();
                        assert!(tree.apply(&ctx, &modules).await.is_err());
                        tree.replace(
                            "bad",
                            ConfigNode::Plugin {
                                id: "bad".into(),
                                module: "absent".into(),
                                config: json!(1),
                                disabled: false,
                            },
                        )
                        .unwrap();
                        assert!(tree.apply(&ctx, &modules).await.is_err());
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        owner.state().state,
        cordis_rs::FiberState::Active,
        "{:?}",
        owner.state()
    );
    assert!(seen.lock().unwrap().is_empty());
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn cancelling_apply_reclaims_the_unreturned_controller_and_started_children() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let started = Arc::new(tokio::sync::Notify::new());
    let cleaned = Arc::new(tokio::sync::Notify::new());
    let cancel = Arc::new(tokio::sync::Notify::new());
    let modules = ModuleCatalog::default();
    let entered = started.clone();
    let cleanup = cleaned.clone();
    let module = PluginModule::new(move || {
        let entered = entered.clone();
        let cleanup = cleanup.clone();
        FunctionPlugin::new("slow-module", move |ctx: PluginRunContext, _: Arc<()>| {
            let entered = entered.clone();
            let cleanup = cleanup.clone();
            async move {
                ctx.defer_sync("signal cleanup", move || {
                    cleanup.notify_one();
                    Ok::<_, Infallible>(())
                })
                .unwrap();
                entered.notify_one();
                std::future::pending::<()>().await;
                Ok::<_, Infallible>(())
            }
        })
    });
    modules
        .register(
            "slow",
            ModuleExports {
                default: Some(module),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    let cancelled = cancel.clone();
    let root = runtime.context();
    let owner = root.spawn(PreparedPlugin::prepare(FunctionPlugin::new("cancel-owner", move |ctx: PluginRunContext, _: Arc<()>| {
        let modules = modules.clone(); let cancel = cancelled.clone();
        async move {
            let mut tree = ConfigTree::default();
            tree.create(None, 0, ConfigNode::Plugin { id: "slow-child".into(), module: "slow".into(), config: json!(null), disabled: false }).unwrap();
            tokio::select! {
                result = tree.apply(&ctx, &modules) => panic!("unexpected apply completion: {}", result.is_ok()),
                _ = cancel.notified() => (),
            }
            Ok::<_, Infallible>(())
        }
    }), ()).unwrap());
    tokio::pin!(owner);
    tokio::select! {
        result = &mut owner => panic!("owner completed before cancellation: {}", result.is_ok()),
        _ = started.notified() => (),
    }
    cancel.notify_one();
    let owner = owner.await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), cleaned.notified())
        .await
        .unwrap();
    owner.dispose().await.unwrap();
}
