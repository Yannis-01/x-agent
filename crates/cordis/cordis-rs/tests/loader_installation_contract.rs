#![cfg(feature = "loader")]

use cordis_rs::{
    FiberHandle, FiberState, PluginRunContext, Runtime,
    loader::{
        ConfigNode, ConfigTree, LiveNode, ModuleCatalog, ModuleExports, PluginModule, TreeLoader,
    },
    sdk::FunctionPlugin,
};
use serde_json::json;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

async fn owner(runtime: &Runtime) -> (FiberHandle, PluginRunContext) {
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Arc::new(Mutex::new(Some(send)));
    let owner = runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "installation-owner",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let send = send.lock().unwrap().take();
                    async move {
                        let _ = send.unwrap().send(ctx);
                        Ok::<_, Infallible>(())
                    }
                },
            ),
            (),
        )
        .await
        .unwrap();
    (owner, receive.await.unwrap())
}

fn modules() -> ModuleCatalog {
    let modules = ModuleCatalog::default();
    modules
        .register(
            "entry",
            ModuleExports {
                default: Some(PluginModule::new(|| {
                    FunctionPlugin::new("installed", |_, fail: Arc<bool>| async move {
                        if *fail {
                            Err(std::io::Error::other("apply rejected"))
                        } else {
                            Ok(())
                        }
                    })
                })),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    modules
}

fn node(id: &str, fail: bool) -> ConfigNode {
    ConfigNode::Plugin {
        id: id.into(),
        module: "entry".into(),
        config: json!(fail),
        disabled: false,
    }
}

#[tokio::test]
async fn one_shot_keeps_failed_entries_while_reconciliation_restores_previous_input() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, scope) = owner(&runtime).await;
    let modules = modules();
    let mut failed = ConfigTree::default();
    failed.create(None, 0, node("failed", true)).unwrap();
    let one_shot = failed.apply(&scope, &modules).await.unwrap();
    assert_eq!(
        one_shot.get("failed").unwrap().fiber.unwrap().state,
        FiberState::Failed
    );

    let edited = TreeLoader::owned(&scope, modules).await.unwrap();
    let mut original = ConfigTree::default();
    original.create(None, 0, node("existing", false)).unwrap();
    let before = edited
        .apply(0, original, std::env::current_dir().unwrap())
        .await
        .unwrap();
    let error = edited
        .replace(before.revision, "existing".into(), node("existing", true))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("entry existing failed to start"));
    let restored = edited.store("existing").unwrap();
    assert_eq!(restored.options, node("existing", false));
    assert_eq!(
        restored.runtime.unwrap().fiber.unwrap().state,
        FiberState::Active
    );
    owner.dispose().await.unwrap();
    assert!(one_shot.entries().is_empty());
    assert!(edited.live().entries().is_empty());
}

#[tokio::test]
async fn both_entry_points_preserve_nested_order_and_their_original_metadata() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, scope) = owner(&runtime).await;
    let modules = modules();
    let mut tree = ConfigTree::default();
    tree.create(
        None,
        0,
        ConfigNode::Group {
            id: "group".into(),
            disabled: false,
            children: vec![
                node("first", false),
                ConfigNode::Group {
                    id: "nested".into(),
                    disabled: false,
                    children: vec![node("second", false)],
                },
            ],
        },
    )
    .unwrap();
    tree.create(None, 1, node("last", false)).unwrap();
    let one_shot = tree.apply(&scope, &modules).await.unwrap();
    let edited = TreeLoader::owned(&scope, modules).await.unwrap();
    let base = std::env::current_dir().unwrap();
    let memory_source = base.canonicalize().unwrap().join(".cordis-memory.json");
    edited.apply(0, tree, base).await.unwrap();
    for (live, resolved_metadata) in [(one_shot, false), (edited.live(), true)] {
        assert_eq!(
            live.root_children(),
            vec![
                LiveNode::Group("group".into()),
                LiveNode::Entry("last".into())
            ]
        );
        assert_eq!(
            live.get_group("group").unwrap().children,
            vec![
                LiveNode::Entry("first".into()),
                LiveNode::Group("nested".into())
            ]
        );
        assert_eq!(
            live.get_group("nested").unwrap().children,
            vec![LiveNode::Entry("second".into())]
        );
        for id in ["first", "second", "last"] {
            let entry = live.fiber(id).unwrap().entry().unwrap();
            let metadata = entry.metadata().unwrap();
            assert_eq!(metadata.options, node(id, false));
            assert_eq!(
                metadata.source.as_ref(),
                resolved_metadata.then_some(&memory_source)
            );
            assert_eq!(metadata.module.is_some(), resolved_metadata);
        }
    }
    owner.dispose().await.unwrap();
}
