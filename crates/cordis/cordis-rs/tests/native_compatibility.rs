use cordis_rs::{
    FiberState, Plugin, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

#[tokio::test]
async fn context_extensions_and_base_url_inherit_without_mutating_parent() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let parent = root.with_extension(17_u32).with_base_url("file:///parent/");
    let child = parent
        .with_child_event_scope()
        .with_extension(23_u32)
        .with_extension(String::from("session"));
    assert_eq!(*parent.extension::<u32>().unwrap(), 17);
    assert_eq!(*child.extension::<u32>().unwrap(), 23);
    assert_eq!(&*child.extension::<String>().unwrap(), "session");
    assert_eq!(child.base_url(), Some("file:///parent/"));
    assert!(root.extension::<u32>().is_none());
    assert!(child.root().extension::<u32>().is_none());
    assert!(child.root().base_url().is_none());
    assert!(
        Runtime::new(tokio::runtime::Handle::current())
            .context()
            .extension::<u32>()
            .is_none()
    );
}

#[tokio::test]
async fn registry_and_current_fiber_resolve_the_same_runtime_identity() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context().with_extension(42_u32);
    let identities = Arc::new(Mutex::new(Vec::new()));
    let seen = identities.clone();
    let plugin = FunctionPlugin::new("identity", move |ctx: PluginRunContext, _: Arc<()>| {
        let seen = seen.clone();
        async move {
            assert_eq!(*ctx.extension::<u32>().unwrap(), 42);
            seen.lock().unwrap().push(ctx.fiber().unwrap().id());
            Ok::<_, Infallible>(())
        }
    });
    let identity = plugin.identity();
    let first = root
        .spawn(PreparedPlugin::prepare(plugin.clone(), ()).unwrap())
        .await
        .unwrap();
    let second = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        identities.lock().unwrap().as_slice(),
        &[first.id(), second.id()]
    );
    let registry = root.registry();
    assert_eq!(registry.len(), 2);
    assert_eq!(registry.get(first.id()).unwrap().id(), first.id());
    assert!(registry.has(second.id()));
    assert_eq!(registry.plugin_fibers(identity).len(), 2);
    assert_eq!(first.context().fiber().unwrap().id(), first.id());
    assert!(first.parent_context().fiber().is_none());
    let reports = registry.delete_plugin(identity).await;
    assert_eq!(reports.len(), 2);
    assert!(
        reports
            .into_iter()
            .all(|report| report.unwrap().cleanup_failures.is_empty())
    );
    assert!(registry.is_empty());
}

#[tokio::test]
async fn registry_identity_does_not_merge_different_functions_with_the_same_config_type_or_name() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let first = FunctionPlugin::new("same-name", |_: PluginRunContext, _: Arc<()>| async {
        Ok::<_, Infallible>(())
    });
    let second = FunctionPlugin::new("same-name", |_: PluginRunContext, _: Arc<()>| async {
        Ok::<_, Infallible>(())
    });
    let first_id = first.identity();
    let second_id = second.identity();
    assert_ne!(first_id, second_id);
    let root = runtime.context();
    let first_handle = root
        .spawn(PreparedPlugin::prepare(first, ()).unwrap())
        .await
        .unwrap();
    let second_handle = root
        .spawn(PreparedPlugin::prepare(second, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(root.registry().delete_plugin(first_id).await.len(), 1);
    assert_eq!(first_handle.state().state, FiberState::Disposed);
    assert_eq!(second_handle.state().state, FiberState::Active);
    assert!(!root.registry().has_plugin(first_id));
    assert!(root.registry().has_plugin(second_id));
    second_handle.dispose().await.unwrap();
}

#[tokio::test]
async fn owned_children_are_recreated_on_restart_and_drained_on_disposal() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let cleaned = Arc::new(AtomicUsize::new(0));
    let counter = cleaned.clone();
    let plugin = FunctionPlugin::new("parent", move |ctx: PluginRunContext, _: Arc<()>| {
        let counter = counter.clone();
        async move {
            let child = FunctionPlugin::new("child", move |ctx: PluginRunContext, _: Arc<()>| {
                let counter = counter.clone();
                async move {
                    ctx.defer("child cleanup", move || async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, Infallible>(())
                    })
                    .map_err(io::Error::other)?;
                    Ok::<_, io::Error>(())
                }
            });
            ctx.mount(PreparedPlugin::prepare(child, ()).unwrap())
                .await
                .map_err(io::Error::other)?;
            Ok::<_, io::Error>(())
        }
    });
    let parent = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(runtime.snapshot().fibers.len(), 2);
    assert_eq!(parent.state().state, FiberState::Active);
    parent.restart().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.snapshot().fibers.len(), 2);
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
    assert!(runtime.snapshot().fibers.is_empty());
}

#[tokio::test]
async fn failed_parent_rolls_back_delivered_owned_child() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let plugin = FunctionPlugin::new(
        "failed-parent",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            let child = FunctionPlugin::new("child", |_: PluginRunContext, _: Arc<()>| async {
                Ok::<_, Infallible>(())
            });
            ctx.mount(PreparedPlugin::prepare(child, ()).unwrap())
                .await
                .map_err(io::Error::other)?;
            Err::<(), _>(io::Error::other("parent failed after child admission"))
        },
    );
    let parent = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(parent.state().state, FiberState::Failed);
    assert_eq!(runtime.snapshot().fibers.len(), 1);
    parent.dispose().await.unwrap();
    assert!(runtime.snapshot().fibers.is_empty());
}

#[tokio::test]
async fn effect_diagnostics_track_manual_disposal_and_validation_precedes_admission() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let effects = Arc::new(Mutex::new(Vec::new()));
    let captured = effects.clone();
    let plugin = FunctionPlugin::new("effects", move |ctx: PluginRunContext, _: Arc<u32>| {
        let captured = captured.clone();
        async move {
            let effect = ctx
                .defer("resource", || async { Ok::<_, Infallible>(()) })
                .unwrap();
            captured.lock().unwrap().push(effect);
            Ok::<_, Infallible>(())
        }
    })
    .validate(|value| {
        if value == 0 {
            Err(io::Error::other("zero invalid"))
        } else {
            Ok(value)
        }
    });
    assert!(PreparedPlugin::prepare(plugin.clone(), 0).is_err());
    assert!(runtime.snapshot().fibers.is_empty());
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, 1).unwrap())
        .await
        .unwrap();
    let effect = effects.lock().unwrap().pop().unwrap();
    assert_eq!(&*effect.meta().label, "resource");
    assert_eq!(&*fiber.get_effects()[0].label, "resource");
    assert!(!effect.is_disposed());
    effect.dispose().await.unwrap();
    assert!(effect.is_disposed());
    assert!(fiber.get_effects().is_empty());
    fiber.dispose().await.unwrap();
}
