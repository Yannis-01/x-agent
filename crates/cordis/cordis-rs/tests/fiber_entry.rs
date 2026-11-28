#![cfg(feature = "loader")]
#[path = "support/loader_sources.rs"]
mod support;
use cordis_rs::{PluginRunContext, PreparedPlugin, Runtime, loader::*, sdk::FunctionPlugin};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

async fn owner(runtime: &Runtime) -> (cordis_rs::FiberHandle, LiveLoader) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("entry-owner", move |ctx: PluginRunContext, _: Arc<()>| {
                    *out.lock().unwrap() = Some(LiveLoader::owned(&ctx).unwrap());
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let live = saved.lock().unwrap().take().unwrap();
    (fiber, live)
}
fn probe(seen: Arc<Mutex<Vec<LoaderEntry>>>) -> PreparedPlugin<FunctionPlugin<u32>> {
    PreparedPlugin::prepare(
        FunctionPlugin::new("entry-probe", move |ctx: PluginRunContext, _: Arc<u32>| {
            let seen = seen.clone();
            async move {
                let fiber = ctx.fiber().unwrap();
                let entry = fiber.entry().unwrap();
                assert_eq!(entry.fiber().unwrap().id(), fiber.id());
                assert_ne!(
                    fiber.parent_context().fiber().and_then(|p| p.entry()),
                    Some(entry.clone())
                );
                seen.lock().unwrap().push(entry.clone());
                ctx.mount(
                    PreparedPlugin::prepare(
                        FunctionPlugin::new(
                            "ordinary-child",
                            move |child: PluginRunContext, _: Arc<()>| {
                                assert_eq!(child.fiber().unwrap().entry(), Some(entry.clone()));
                                async { Ok::<_, Infallible>(()) }
                            },
                        ),
                        (),
                    )
                    .unwrap(),
                )
                .await
                .unwrap();
                Ok::<_, Infallible>(())
            }
        }),
        1,
    )
    .unwrap()
}

#[tokio::test]
async fn entry_precedes_apply_is_inherited_and_survives_enable_restart_and_group_moves() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, live) = owner(&runtime).await;
    assert!(owner.entry().is_none());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let row = live.insert("row", probe(seen.clone()), true).await.unwrap();
    let entry = live.fiber("row").unwrap().entry().unwrap();
    assert_eq!(entry.key(), "row");
    assert_eq!(entry.id(), "row");
    assert_eq!(entry, live.entry("row").unwrap());
    let disabled = live.disable("row", row.revision).await.unwrap().entry;
    assert!(entry.fiber().is_none());
    let enabled = live.enable("row", disabled.revision).await.unwrap();
    assert_eq!(entry, live.fiber("row").unwrap().entry().unwrap());
    let old_root = entry.fiber().unwrap().id();
    assert_ne!(old_root, row.fiber.unwrap().fiber_id);
    live.insert_group(LiveLocation::root(), "group", LiveGroupSpec::new().scoped())
        .await
        .unwrap();
    let moved = live
        .move_entry("row", enabled.revision, LiveLocation::in_group("group"))
        .await
        .unwrap();
    assert!(moved.error.is_none());
    assert_eq!(entry, live.fiber("row").unwrap().entry().unwrap());
    assert_ne!(entry.fiber().unwrap().id(), old_root);
    assert!(seen.lock().unwrap().iter().all(|e| e == &entry));
    live.remove("row", moved.entry.revision).await.unwrap();
    assert!(entry.snapshot().is_none());
    assert!(entry.loader().is_none());
    live.insert("row", probe(Arc::new(Mutex::new(Vec::new()))), true)
        .await
        .unwrap();
    assert_ne!(entry, live.entry("row").unwrap());
    assert!(entry.loader().is_none());
    owner.dispose().await.unwrap();
    assert!(runtime.snapshot().fibers.is_empty());
}

#[tokio::test]
async fn configured_entry_exposes_original_options_source_module_and_replacement_identity() {
    use support::*;
    let directory = Directory::new();
    directory.module("plugin.json", 1);
    let file = directory.0.join("root.json");
    let options = node("row", "plugin.json", 7);
    tree(vec![options.clone()]).save(&file).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, live) = owner(&runtime).await;
    let parent = owner.context();
    let modules = ModuleCatalog::with_provider(Arc::new(Sources::new(&directory)));
    let scope = Arc::new(Mutex::new(None));
    let output = scope.clone();
    let tree_owner = parent
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "tree-entry-owner",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let modules = modules.clone();
                        let output = output.clone();
                        async move {
                            *output.lock().unwrap() =
                                Some(TreeLoader::owned(&ctx, modules).await.unwrap());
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
    let controller = scope.lock().unwrap().take().unwrap();
    let loaded = controller.load(0, file.clone()).await.unwrap();
    let fiber = controller.live().fiber("row").unwrap();
    let entry = fiber.entry().unwrap();
    let metadata = entry.metadata().unwrap();
    assert_eq!(metadata.options, options);
    assert_eq!(metadata.source, Some(file));
    assert_eq!(
        metadata.module.as_ref().unwrap().location.source,
        Some(directory.0.join("plugin.json"))
    );
    controller
        .replace(loaded.revision, "row".into(), node("row", "plugin.json", 8))
        .await
        .unwrap();
    let replacement = controller.live().fiber("row").unwrap().entry().unwrap();
    assert_eq!(entry.id(), replacement.id());
    assert_ne!(entry, replacement);
    assert!(entry.snapshot().is_none());
    assert!(entry.loader().is_none());
    assert_eq!(
        replacement.metadata().unwrap().options,
        node("row", "plugin.json", 8)
    );
    let invalid = live.with_entry_metadata(EntryMetadata {
        options: node("other", "module", 1),
        source: None,
        module: None,
    });
    assert!(matches!(
        invalid
            .insert("row", probe(Arc::new(Mutex::new(Vec::new()))), true)
            .await,
        Err(LiveLoaderError::InvalidEntryMetadata)
    ));
    tree_owner.dispose().await.unwrap();
    owner.dispose().await.unwrap();
    assert!(runtime.snapshot().fibers.is_empty());
}

#[tokio::test]
async fn nested_controllers_override_inherited_entry_without_owning_the_runtime() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, live) = owner(&runtime).await;
    let captured = Arc::new(Mutex::new(None));
    let out = captured.clone();
    live.insert(
        "outer",
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "nested-controller",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let out = out.clone();
                    async move {
                        let outer = ctx.fiber().unwrap().entry().unwrap();
                        let nested = LiveLoader::owned(&ctx).unwrap();
                        let output = out.clone();
                        nested
                            .insert(
                                "inner",
                                PreparedPlugin::prepare(
                                    FunctionPlugin::new(
                                        "nested-child",
                                        move |child: PluginRunContext, _: Arc<()>| {
                                            let entry = child.fiber().unwrap().entry().unwrap();
                                            assert_ne!(entry, outer);
                                            assert_eq!(entry.id(), "outer:inner");
                                            *output.lock().unwrap() = Some(entry);
                                            async { Ok::<_, Infallible>(()) }
                                        },
                                    ),
                                    (),
                                )
                                .unwrap(),
                                true,
                            )
                            .await
                            .unwrap();
                        Ok::<_, Infallible>(())
                    }
                },
            ),
            (),
        )
        .unwrap(),
        true,
    )
    .await
    .unwrap();
    let entry = captured.lock().unwrap().take().unwrap();
    assert!(entry.loader().is_some());
    let root = entry.fiber().unwrap();
    let expected = entry.clone();
    let planted = root
        .context()
        .with_extension(live.entry("outer").unwrap())
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "ordinary-extension-data",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        assert_eq!(ctx.fiber().unwrap().entry(), Some(expected.clone()));
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(entry.fiber().unwrap().id(), root.id());
    planted.dispose().await.unwrap();
    owner.dispose().await.unwrap();
    assert!(entry.loader().is_none());
    assert!(entry.fiber().is_none());
    assert!(runtime.snapshot().fibers.is_empty());
}
