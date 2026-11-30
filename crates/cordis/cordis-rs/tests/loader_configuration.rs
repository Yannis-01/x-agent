#![cfg(feature = "loader")]
#[path = "support/loader_sources.rs"]
mod support;
use cordis_rs::{
    InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service, loader::*, sdk::FunctionPlugin,
};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use support::*;

async fn owner(runtime: &Runtime, modules: ModuleCatalog) -> (cordis_rs::FiberHandle, TreeLoader) {
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("tree-service", move |ctx: PluginRunContext, _: Arc<()>| {
                    let modules = modules.clone();
                    async move {
                        let loader = TreeLoader::owned(&ctx, modules)
                            .await
                            .map_err(std::io::Error::other)?;
                        ctx.provide(Arc::new(loader))
                            .map_err(std::io::Error::other)?;
                        Ok::<_, std::io::Error>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        fiber.state().state,
        cordis_rs::FiberState::Active,
        "{:?}",
        fiber.state()
    );
    let loader = (*runtime.context().lookup_service::<TreeLoader>().unwrap()).clone();
    (fiber, loader)
}

#[test]
fn includes_preserve_source_identity_move_between_files_and_detect_unsaved_conflicts() {
    let directory = Directory::new();
    let root = directory.0.join("root.json");
    let child = directory.0.join("child.json");
    write_tree(&child, vec![node("a", "./entry.json", 2)]);
    let mut source = tree(vec![node("root", "entry.json", 3)]);
    source
        .include(ConfigInclude {
            id: "include".into(),
            file: "child.json".into(),
            disabled: false,
        })
        .unwrap();
    source.save(&root).unwrap();
    let mut document = ConfigDocument::load(&root).unwrap();
    let original_child = std::fs::read(&child).unwrap();
    std::fs::remove_file(&child).unwrap();
    assert!(document.tree().is_ok());
    assert!(document.refresh().is_err());
    std::fs::write(&child, original_child).unwrap();
    assert_eq!(document.source("include:a").unwrap().unwrap(), child);
    assert_eq!(
        document
            .module_request("include:a", "./entry.json")
            .unwrap()
            .base,
        directory.0
    );
    document.set_enabled("include", false).unwrap();
    assert!(matches!(
        document.tree().unwrap().store("include").unwrap(),
        ConfigNode::Group { disabled: true, .. }
    ));
    document.set_enabled("include", true).unwrap();
    let moved = document.move_entry("root", Some("include"), 0).unwrap();
    assert_eq!(moved, "include:root");
    document
        .replace("include:a", node("include:a", "./entry.json", 5))
        .unwrap();
    document.save().unwrap();
    assert!(ConfigTree::load(&root).unwrap().store("root").is_none());
    assert!(ConfigTree::load(&child).unwrap().store("root").is_some());
    let bytes = std::fs::read(&root).unwrap();
    document
        .replace("include:a", node("a", "./entry.json", 7))
        .unwrap();
    assert!(document.refresh().is_err());
    write_tree(&child, vec![node("external", "entry.json", 9)]);
    assert!(matches!(document.save(), Err(ConfigTreeError::Conflict(_))));
    assert_eq!(std::fs::read(&root).unwrap(), bytes);
    assert!(
        ConfigTree::load(&child)
            .unwrap()
            .store("external")
            .is_some()
    );
    let mut fresh = ConfigDocument::load(&root).unwrap();
    fresh.remove("include").unwrap();
    fresh.save().unwrap();
    assert!(ConfigTree::load(&root).unwrap().includes().is_empty());
    let memory = ConfigDocument::from_tree(
        tree(vec![node("saved", "entry.json", 4)]),
        directory.0.clone(),
    )
    .unwrap();
    let target = directory.0.join("saved.json");
    let saved = memory.save_as(&target).unwrap();
    assert!(!saved.changed().unwrap());
    assert!(saved.tree().unwrap().store("saved").is_some());
    assert!(memory.save_as(&target).is_err());
    let mut cycle = ConfigTree::default();
    cycle
        .include(ConfigInclude {
            id: "cycle".into(),
            file: "root.json".into(),
            disabled: false,
        })
        .unwrap();
    cycle.save(&root).unwrap();
    assert!(ConfigDocument::load(&root).is_err());
}

#[tokio::test]
async fn reconciliation_preserves_untouched_fibers_and_rolls_back_failed_replacement() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    directory.write("bad.json", json!({"value":9,"apply_fail":true}));
    let source = Sources::new(&directory);
    let catalog = ModuleCatalog::with_provider(Arc::new(source.clone()));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime, catalog).await;
    let first = loader
        .apply(
            0,
            tree(vec![node("a", "entry.json", 2), node("b", "entry.json", 3)]),
            directory.0.clone(),
        )
        .await
        .unwrap();
    let stable = loader
        .store("a")
        .unwrap()
        .runtime
        .unwrap()
        .fiber
        .unwrap()
        .fiber_id;
    let second = loader
        .replace(first.revision, "b".into(), node("b", "entry.json", 4))
        .await
        .unwrap();
    assert_eq!(
        loader
            .store("a")
            .unwrap()
            .runtime
            .unwrap()
            .fiber
            .unwrap()
            .fiber_id,
        stable
    );
    assert!(
        loader
            .replace(second.revision, "b".into(), node("b", "entry.json", 0))
            .await
            .is_err()
    );
    assert!(
        loader
            .replace(second.revision, "b".into(), node("b", "bad.json", 5))
            .await
            .is_err()
    );
    assert_eq!(loader.snapshot().revision, second.revision);
    assert!(
        matches!(loader.store("b").unwrap().options, ConfigNode::Plugin { config, .. } if config == json!(4))
    );
    assert_eq!(
        loader
            .store("b")
            .unwrap()
            .runtime
            .unwrap()
            .fiber
            .unwrap()
            .state,
        cordis_rs::FiberState::Active
    );
    assert_eq!(
        loader
            .store("a")
            .unwrap()
            .runtime
            .unwrap()
            .fiber
            .unwrap()
            .fiber_id,
        stable
    );
    let third = loader
        .set_enabled(second.revision, "a".into(), false)
        .await
        .unwrap();
    assert!(loader.store("a").unwrap().runtime.unwrap().fiber.is_none());
    assert!(
        loader
            .create(second.revision, None, 0, node("stale", "entry.json", 1))
            .await
            .is_err()
    );
    loader
        .set_enabled(third.revision, "a".into(), true)
        .await
        .unwrap();
    parent.dispose().await.unwrap();
    assert!(loader.live().entries().is_empty());
    assert!(runtime.snapshot().fibers.is_empty());
    assert!(loader.settle().await.is_err());
}

#[tokio::test]
async fn file_refresh_reloads_only_changed_roots_and_rejects_bad_or_unsaved_changes() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let root = directory.0.join("root.json");
    let child = directory.0.join("child.json");
    write_tree(&child, vec![node("a", "entry.json", 2)]);
    let mut initial = tree(vec![node("stable", "entry.json", 3)]);
    initial
        .include(ConfigInclude {
            id: "include".into(),
            file: "child.json".into(),
            disabled: false,
        })
        .unwrap();
    initial.save(&root).unwrap();
    let source = Sources::new(&directory);
    let catalog = ModuleCatalog::with_provider(Arc::new(source.clone()));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime, catalog).await;
    loader.load(0, root.clone()).await.unwrap();
    let stable = loader
        .store("stable")
        .unwrap()
        .runtime
        .unwrap()
        .fiber
        .unwrap()
        .fiber_id;
    write_tree(&child, vec![node("a", "entry.json", 7)]);
    let refreshed = loader.refresh().await.unwrap();
    assert!(
        matches!(loader.store("include:a").unwrap().options, ConfigNode::Plugin { config, .. } if config == json!(7))
    );
    assert_eq!(
        loader
            .store("stable")
            .unwrap()
            .runtime
            .unwrap()
            .fiber
            .unwrap()
            .fiber_id,
        stable
    );
    std::fs::write(&child, b"broken JSON").unwrap();
    assert!(loader.refresh().await.is_err());
    assert_eq!(loader.snapshot().revision, refreshed.revision);
    write_tree(&child, vec![node("a", "entry.json", 8)]);
    loader.refresh().await.unwrap();
    let snapshot = loader.snapshot();
    loader
        .replace(
            snapshot.revision,
            "include:a".into(),
            node("a", "entry.json", 9),
        )
        .await
        .unwrap();
    write_tree(&child, vec![node("external", "entry.json", 1)]);
    assert!(loader.save(loader.snapshot().revision, None).await.is_err());
    assert!(loader.refresh().await.is_err());
    assert!(loader.store("include:a").is_some());
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn source_polling_reloads_dependency_changes_and_stops_with_parent() {
    let directory = Directory::new();
    directory.write("entry.json", json!({"value":1,"dependencies":["dep.json"]}));
    directory.module("dep.json", 2);
    let source = Sources::new(&directory);
    let catalog = ModuleCatalog::with_provider(Arc::new(source.clone()));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let captured = Arc::new(Mutex::new(None));
    let export = captured.clone();
    let base = directory.0.clone();
    let parent = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("watch-owner", move |ctx: PluginRunContext, _: Arc<()>| {
                    let catalog = catalog.clone();
                    let export = export.clone();
                    let base = base.clone();
                    async move {
                        let loader = TreeLoader::owned(&ctx, catalog)
                            .await
                            .map_err(std::io::Error::other)?;
                        loader
                            .apply(0, tree(vec![node("a", "entry.json", 1)]), base)
                            .await
                            .map_err(std::io::Error::other)?;
                        loader.watch(&ctx, Duration::from_millis(5)).unwrap();
                        *export.lock().unwrap() = Some(loader);
                        Ok::<_, std::io::Error>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let loader = captured.lock().unwrap().take().unwrap();
    let revision = loader.snapshot().revision;
    directory.module("dep.json", 5);
    tokio::time::timeout(Duration::from_secs(5), async {
        while loader.snapshot().revision == revision {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(source.loads.lock().unwrap()["entry.json"], 2);
    assert!(!source.cleaned.lock().unwrap().is_empty());
    parent.dispose().await.unwrap();
    let after = source.loads.lock().unwrap().clone();
    directory.module("dep.json", 8);
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(*source.loads.lock().unwrap(), after);
}

struct Policy(u64);
#[tokio::test]
async fn transferring_between_controllers_preserves_source_identity_and_restores_on_rejection() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let sources = Sources::new(&directory);
    let modules = ModuleCatalog::with_provider(Arc::new(sources));
    let first_runtime = Runtime::new(tokio::runtime::Handle::current());
    let second_runtime = Runtime::new(tokio::runtime::Handle::current());
    let (first_owner, first) = owner(&first_runtime, modules.clone()).await;
    let (second_owner, second) = owner(&second_runtime, modules).await;
    first
        .apply(
            0,
            tree(vec![node("a", "entry.json", 3)]),
            directory.0.clone(),
        )
        .await
        .unwrap();
    second
        .apply(
            0,
            tree(vec![node("collision", "entry.json", 5)]),
            directory.0.clone(),
        )
        .await
        .unwrap();
    assert!(
        first
            .transfer_to(
                first.snapshot().revision,
                second.clone(),
                0,
                "a".into(),
                None,
                1
            )
            .await
            .is_err()
    );
    assert!(first.store("a").is_some());
    assert!(second.store("a").is_none());
    first
        .transfer_to(
            first.snapshot().revision,
            second.clone(),
            second.snapshot().revision,
            "a".into(),
            None,
            1,
        )
        .await
        .unwrap();
    assert!(first.store("a").is_none());
    assert!(second.store("a").unwrap().runtime.unwrap().fiber.is_some());
    first_owner.dispose().await.unwrap();
    assert!(second.store("a").unwrap().runtime.unwrap().fiber.is_some());
    second_owner.dispose().await.unwrap();
}

#[tokio::test]
async fn cancelling_the_waiter_does_not_cancel_an_accepted_configuration_edit() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let catalog = ModuleCatalog::default();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let entered = started.clone();
    let wait = release.clone();
    catalog
        .register(
            "slow",
            ModuleExports {
                default: Some(PluginModule::new(move || {
                    let entered = entered.clone();
                    let wait = wait.clone();
                    FunctionPlugin::new("slow", move |_: PluginRunContext, _: Arc<u64>| {
                        let entered = entered.clone();
                        let wait = wait.clone();
                        async move {
                            entered.notify_one();
                            wait.notified().await;
                            Ok::<_, std::io::Error>(())
                        }
                    })
                })),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    let (parent, loader) = owner(&runtime, catalog).await;
    let request = {
        let loader = loader.clone();
        tokio::spawn(async move { loader.create(0, None, 0, node("accepted", "slow", 1)).await })
    };
    started.notified().await;
    request.abort();
    let _ = request.await;
    release.notify_one();
    let snapshot = tokio::time::timeout(Duration::from_secs(5), loader.settle())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.revision, 1);
    assert!(
        loader
            .store("accepted")
            .unwrap()
            .runtime
            .unwrap()
            .fiber
            .is_some()
    );
    parent.dispose().await.unwrap();
}
impl Service for Policy {
    const NAME: &'static str = "configuration.policy";
}
#[tokio::test]
async fn declared_service_changes_recompute_configuration_without_losing_the_raw_input() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let source = Sources::new(&directory);
    let catalog = ModuleCatalog::with_provider(Arc::new(source.clone()));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let publication = Arc::new(Mutex::new(None));
    let export = publication.clone();
    let provider = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("policy", move |ctx: PluginRunContext, _: Arc<()>| {
                    let export = export.clone();
                    async move {
                        *export.lock().unwrap() = Some(ctx.provide(Arc::new(Policy(2))).unwrap());
                        Ok::<_, std::io::Error>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let filename = directory
        .0
        .join("entry.json")
        .to_string_lossy()
        .into_owned();
    let configured = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                ConfigTreePlugin::new(
                    catalog,
                    InjectSpec::none().require::<Policy>(),
                    |context, input| {
                assert!(matches!(input.store("a").unwrap(), ConfigNode::Plugin { config, .. } if config == &json!(1)));
                        let value = context
                            .get::<Policy>()
                            .map_err(|error| ConfigTreeError::Invalid(error.to_string()))?
                            .call(|policy, _| policy.0)
                            .unwrap();
                        let mut candidate = input.clone();
                        let ConfigNode::Plugin { module, .. } = candidate.store("a").unwrap()
                        else {
                            unreachable!()
                        };
                        candidate.replace("a", node("a", module, value))?;
                        Ok(candidate)
                    },
                ),
                tree(vec![node("a", &filename, 1)]),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        configured.state().state,
        cordis_rs::FiberState::Active,
        "{:?}",
        configured.state()
    );
    let mut control = publication.lock().unwrap().take().unwrap();
    control.set(Some(Arc::new(Policy(8)))).unwrap();
    control.refresh().unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(loader) = runtime.context().lookup_service::<TreeLoader>() {
                let _ = loader.settle().await;
                if matches!(loader.store("a").map(|entry| entry.options), Some(ConfigNode::Plugin { config, .. }) if config == json!(8)) { break; }
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert_eq!(source.applied.lock().unwrap().last().unwrap().1, 8);
    configured.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[test]
fn save_as_persists_pending_include_edits_and_keeps_the_loaded_document_clean() {
    let directory = Directory::new();
    let child = directory.0.join("child.json");
    let root = directory.0.join("root.json");
    write_tree(&child, vec![node("a", "entry.json", 1)]);
    let mut source = tree(vec![]);
    source
        .include(ConfigInclude {
            id: "include".into(),
            file: "child.json".into(),
            disabled: false,
        })
        .unwrap();
    source.save(&root).unwrap();
    let mut document = ConfigDocument::load(&root).unwrap();
    document
        .replace("include:a", node("a", "entry.json", 9))
        .unwrap();
    let saved = document.save_as(&directory.0.join("copy.json")).unwrap();
    assert!(!saved.dirty());
    assert!(
        matches!(saved.tree().unwrap().store("include:a"), Some(ConfigNode::Plugin { config, .. }) if config == &json!(9))
    );
    assert!(
        matches!(ConfigTree::load(&child).unwrap().store("a"), Some(ConfigNode::Plugin { config, .. }) if config == &json!(9))
    );
}
#[test]
fn concurrent_config_writers_cannot_both_overwrite_the_same_saved_revision() {
    let directory = Directory::new();
    let root = directory.0.join("root.json");
    write_tree(&root, vec![node("a", "entry.json", 1)]);
    let mut first = ConfigDocument::load(&root).unwrap();
    let mut second = first.clone();
    first.replace("a", node("a", "entry.json", 2)).unwrap();
    second.replace("a", node("a", "entry.json", 3)).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let a = barrier.clone();
    let b = barrier.clone();
    let first = std::thread::spawn(move || {
        a.wait();
        first.save()
    });
    let second = std::thread::spawn(move || {
        b.wait();
        second.save()
    });
    barrier.wait();
    let outcomes = [first.join().unwrap(), second.join().unwrap()];
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Err(ConfigTreeError::Conflict(_))))
            .count(),
        1
    );
}
#[cfg(unix)]
#[test]
fn saving_an_existing_private_configuration_preserves_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let directory = Directory::new();
    let path = directory.0.join("private.json");
    tree(vec![]).save(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    tree(vec![node("a", "entry.json", 1)]).save(&path).unwrap();
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
#[tokio::test]
async fn failed_reconciliation_restores_root_order_and_removed_missing_sources_do_not_block() {
    let directory = Directory::new();
    directory.module("good.json", 1);
    directory.write("bad.json", json!({"value":2,"apply_fail":true}));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, loader) = owner(
        &runtime,
        ModuleCatalog::with_provider(Arc::new(Sources::new(&directory))),
    )
    .await;
    let before = loader
        .apply(
            0,
            tree(vec![node("a", "good.json", 1), node("b", "good.json", 1)]),
            directory.0.clone(),
        )
        .await
        .unwrap();
    assert!(
        loader
            .apply(
                before.revision,
                tree(vec![node("a", "bad.json", 2), node("b", "good.json", 1)]),
                directory.0.clone()
            )
            .await
            .is_err()
    );
    assert_eq!(
        loader.live().root_children(),
        vec![LiveNode::Entry("a".into()), LiveNode::Entry("b".into())]
    );
    std::fs::remove_file(directory.0.join("good.json")).unwrap();
    loader
        .apply(before.revision, tree(vec![]), directory.0.clone())
        .await
        .unwrap();
    assert!(loader.live().root_children().is_empty());
    owner.dispose().await.unwrap();
}

#[cfg(windows)]
#[test]
fn saving_a_windows_private_configuration_preserves_its_restricted_dacl() {
    fn acl(path: &std::path::Path, restrict: bool) -> String {
        let setup = if restrict {
            "$f=[System.IO.FileInfo]::new($env:CORDIS_ACL_FILE); $a=$f.GetAccessControl(); $a.SetAccessRuleProtection($true,$false); $r=[System.Security.AccessControl.FileSystemAccessRule]::new([System.Security.Principal.WindowsIdentity]::GetCurrent().Name,'FullControl','Allow'); $a.AddAccessRule($r); $f.SetAccessControl($a);"
        } else {
            ""
        };
        let script = format!(
            "$ErrorActionPreference='Stop'; {setup} ([System.IO.FileInfo]::new($env:CORDIS_ACL_FILE)).GetAccessControl().GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)"
        );
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .env("CORDIS_ACL_FILE", path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
    let directory = Directory::new();
    let path = directory.0.join("private.json");
    tree(vec![]).save(&path).unwrap();
    let expected = acl(&path, true);
    tree(vec![node("a", "entry.json", 1)]).save(&path).unwrap();
    assert_eq!(acl(&path, false), expected);
}
