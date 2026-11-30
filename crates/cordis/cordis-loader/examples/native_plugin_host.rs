//! Demonstrates the same ordinary Plugin through direct mounting and Loader HMR.
use cordis_loader::{BuildSpec, LoaderConfig, LoaderPlugin, PluginLoader};
use cordis_plugin_example_contracts::{GreetingRequested, GreetingService};
use cordis_rs::{EventRouting, Runtime};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

async fn current(root: &cordis_rs::Context, expected: &str) {
    tokio::time::timeout(Duration::from_secs(240), async {
        loop {
            if let Ok(service) = root.lookup_service::<GreetingService>()
                && (service.0)("world").is_ok_and(|text| text == expected)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("plugin did not produce {expected}"));
}
fn prepare_source(root: &Path) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("loader crate lives in crates/cordis/cordis-loader");
    let source = root.join("greeting/src");
    std::fs::create_dir_all(&source).unwrap();
    let package = workspace.join("examples/plugins/cordis-plugin");
    for name in ["lib.rs", "plugin.rs"] {
        std::fs::copy(package.join("src").join(name), source.join(name)).unwrap();
    }
    let core = workspace
        .join("crates/cordis/cordis-rs")
        .to_string_lossy()
        .replace('\\', "/");
    let contract = package
        .join("contracts")
        .to_string_lossy()
        .replace('\\', "/");
    std::fs::write(
        root.join("greeting/Cargo.toml"),
        format!(
            r#"[workspace]
[package]
name="ordinary-greeting"
version="0.1.0"
edition="2024"
[dependencies]
cordis-rs={{path="{core}"}}
cordis-plugin-example-contracts={{path="{contract}"}}
serde={{version="1",features=["derive"]}}
"#
        ),
    )
    .unwrap();
    let plugin = source.join("plugin.rs");
    let text = std::fs::read_to_string(&plugin).unwrap();
    let marker = serde_json::to_string(&root.join("reject-old-apply").to_string_lossy()).unwrap();
    std::fs::write(&plugin, text.replace("        let _logger = ctx", &format!("        if std::path::Path::new({marker}).exists() {{ return Err(io::Error::other(\"rollback sentinel\")); }}\n        let _logger = ctx"))).unwrap();
    root.join("greeting/Cargo.toml")
}

fn novel_plugins(root: &Path) -> (BuildSpec, BuildSpec) {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("loader crate lives in crates/cordis/cordis-loader");
    let core = workspace
        .join("crates/cordis/cordis-rs")
        .to_string_lossy()
        .replace('\\', "/");
    let known = workspace
        .join("examples/plugins/cordis-plugin/contracts")
        .to_string_lossy()
        .replace('\\', "/");
    for name in ["novel-contracts", "novel-provider", "novel-consumer"] {
        std::fs::create_dir_all(root.join(name).join("src")).unwrap();
    }
    std::fs::write(
        root.join("novel-contracts/Cargo.toml"),
        format!(
            r#"[workspace]
[package]
name="never-seen-contracts"
version="0.1.0"
edition="2024"
[package.metadata.cordis]
contract=true
[dependencies]
cordis-rs={{path="{core}"}}
"#
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("novel-contracts/src/lib.rs"),
        r#"pub struct Novel(pub std::sync::Arc<dyn Fn()->String+Send+Sync>);
impl cordis_rs::Service for Novel {const NAME:&'static str="never.seen.service";}
"#,
    )
    .unwrap();
    for name in ["novel-provider", "novel-consumer"] {
        std::fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                r#"[workspace]
[package]
name="{name}"
version="0.1.0"
edition="2024"
[dependencies]
cordis-rs={{path="{core}"}}
never-seen-contracts={{path="../novel-contracts"}}
cordis-plugin-example-contracts={{path="{known}"}}
"#
            ),
        )
        .unwrap();
    }
    std::fs::write(
        root.join("novel-provider/src/lib.rs"),
        "mod plugin; pub fn plugin()->plugin::Provider {plugin::Provider}\n",
    )
    .unwrap();
    std::fs::write(root.join("novel-provider/src/plugin.rs"),r#"use cordis_rs::{Plugin,PluginRunContext};
pub struct Provider;
impl Plugin for Provider {
type Config=();type Input=();type PrepareError=std::io::Error;type ApplyError=std::io::Error;
fn name(&self)->&str{"novel-provider"}
fn inject(&self,_:&())->cordis_rs::InjectSpec{cordis_rs::InjectSpec::none()}
fn prepare(&self,_:())->Result<(),std::io::Error>{Ok(())}
async fn apply(&self,ctx:PluginRunContext,_:&())->Result<(),std::io::Error>{
ctx.provide(std::sync::Arc::new(never_seen_contracts::Novel(std::sync::Arc::new(||"novel-v1".into())))).map_err(std::io::Error::other)?;Ok(())}
}
"#).unwrap();
    std::fs::write(
        root.join("novel-consumer/src/lib.rs"),
        "mod plugin; pub fn plugin()->plugin::Consumer {plugin::Consumer}\n",
    )
    .unwrap();
    std::fs::write(root.join("novel-consumer/src/plugin.rs"),r#"use cordis_rs::{Plugin,PluginRunContext,InjectSpec};
pub struct Consumer;
impl Plugin for Consumer {
type Config=();type Input=();type PrepareError=std::io::Error;type ApplyError=std::io::Error;
fn name(&self)->&str{"novel-consumer"}
fn prepare(&self,_:())->Result<(),std::io::Error>{Ok(())}
fn inject(&self,_:&())->InjectSpec{InjectSpec::none().require::<never_seen_contracts::Novel>()}
async fn apply(&self,ctx:PluginRunContext,_:&())->Result<(),std::io::Error>{
let novel=ctx.get::<never_seen_contracts::Novel>().map_err(std::io::Error::other)?;
ctx.provide(std::sync::Arc::new(cordis_plugin_example_contracts::GreetingService(std::sync::Arc::new(move |_|novel.call(|value,_|(value.0)()).map_err(|error|error.to_string()))))).map_err(std::io::Error::other)?;Ok(())}
}
"#).unwrap();
    let spec = |name: &str| BuildSpec {
        id: name.into(),
        manifest: root.join(name).join("Cargo.toml"),
        factory: "plugin".into(),
        prepared_factory: false,
        config: serde_json::Value::Null,
        offline: true,
    };
    (spec("novel-provider"), spec("novel-consumer"))
}

#[tokio::main]
async fn main() {
    let directory = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .expect("trusted directory argument");
    std::fs::create_dir_all(&directory).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let pid = std::process::id();
    let ordinary = root
        .plugin(
            cordis_plugin_example::plugin(),
            cordis_plugin_example::GreetingConfig {
                prefix: "direct".into(),
                cleanup: None,
                fail_apply: false,
            },
        )
        .await
        .unwrap();
    current(&root, "v1: direct world").await;
    ordinary.dispose().await.unwrap();
    let owner = root
        .plugin(LoaderPlugin, LoaderConfig::new(directory.clone()))
        .await
        .unwrap();
    let loader = root.lookup_service::<PluginLoader>().unwrap();
    let manifest = prepare_source(&directory);
    let cleanup = directory.join("cleaned.txt");
    let spec = BuildSpec {
        id: "greeting".into(),
        manifest: manifest.clone(),
        factory: "plugin".into(),
        prepared_factory: false,
        config: json!({"prefix":"hello","cleanup":cleanup}),
        offline: true,
    };
    loader.load(&spec).await.unwrap();
    current(&root, "v1: hello world").await;
    let answer = root
        .query::<GreetingRequested>(EventRouting::Broadcast, "world".into())
        .await
        .unwrap();
    assert_eq!(answer.as_deref(), Some("v1: hello world"));
    let old = root.lookup_service::<GreetingService>().unwrap();
    let mut bad = spec.clone();
    bad.config["prefix"] = json!("");
    assert!(loader.replace(&bad).await.is_err());
    current(&root, "v1: hello world").await;
    let code = std::fs::read_to_string(directory.join("greeting/src/plugin.rs")).unwrap();
    std::fs::write(
        directory.join("greeting/src/plugin.rs"),
        code.replace("\"v1\"", "\"v2\""),
    )
    .unwrap();
    let lease = root.lease_visible::<GreetingService>().unwrap();
    let replacement = {
        let loader = loader.clone();
        let spec = spec.clone();
        tokio::spawn(async move { loader.replace(&spec).await })
    };
    // Building is allowed while the old lease is retained. Waiting for the
    // replacement is done only after releasing that lease.
    tokio::time::timeout(Duration::from_secs(240), async {
        while root.lookup_service::<GreetingService>().is_ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("old provider entered retirement");
    assert_eq!(
        lease.call(|service| (service.0)("world")).unwrap(),
        "v1: hello world"
    );
    drop(lease);
    replacement.await.unwrap().unwrap();
    current(&root, "v2: hello world").await;
    assert!((old.0)("world").is_err());
    drop(old);
    assert_eq!(std::fs::read_to_string(&cleanup).unwrap(), "v1");
    let mut failed = spec.clone();
    failed.config["fail_apply"] = json!(true);
    assert!(
        loader
            .replace(&failed)
            .await
            .unwrap_err()
            .message
            .contains("restored")
    );
    current(&root, "v2: hello world").await;
    let artifacts_before: std::collections::BTreeSet<_> =
        std::fs::read_dir(directory.join(".cordis-artifacts"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
    let watch = loader.watch(spec.clone()).unwrap();
    std::fs::write(directory.join("greeting/src/plugin.rs"), "not Rust").unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if watch.status().error.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    current(&root, "v2: hello world").await;
    let artifacts_after: std::collections::BTreeSet<_> =
        std::fs::read_dir(directory.join(".cordis-artifacts"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
    assert_eq!(
        artifacts_before, artifacts_after,
        "failed build retained its private snapshot"
    );
    let failed_attempt = watch.status().attempts;
    std::fs::write(
        directory.join("greeting/src/plugin.rs"),
        code.replace("\"v1\"", "\"v3\""),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(240), async {
        loop {
            let status = watch.status();
            if status.attempts > failed_attempt && !status.building {
                assert!(
                    status.error.is_none(),
                    "source rebuild failed: {:?}",
                    status.error
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    current(&root, "v3: hello world").await;
    let watch_source = directory.join("greeting/src/plugin.rs");
    std::fs::write(directory.join("greeting/src/version.txt"), "v3").unwrap();
    std::fs::write(
        &watch_source,
        code.replace(
            "const VERSION: &str = \"v1\";",
            "const VERSION: &str = include_str!(\"version.txt\");",
        ),
    )
    .unwrap();
    let previous_attempt = watch.status().attempts;
    tokio::time::timeout(Duration::from_secs(240), async {
        while watch.status().attempts <= previous_attempt || watch.status().building {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert!(watch.status().error.is_none(), "{:?}", watch.status());
    std::fs::write(directory.join("greeting/src/version.txt"), "v6").unwrap();
    current(&root, "v6: hello world").await;
    let helper = directory.join("watch-data");
    std::fs::create_dir_all(helper.join("src")).unwrap();
    std::fs::write(
        helper.join("Cargo.toml"),
        "[workspace]\n[package]\nname='watch-data'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        helper.join("src/lib.rs"),
        "pub const VERSION: &str = \"v6\";",
    )
    .unwrap();
    let manifest_text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        format!("{manifest_text}\nwatch-data={{path=\"../watch-data\"}}\n"),
    )
    .unwrap();
    std::fs::write(
        &watch_source,
        code.replace(
            "const VERSION: &str = \"v1\";",
            "const VERSION: &str = watch_data::VERSION;",
        ),
    )
    .unwrap();
    let previous_attempt = watch.status().attempts;
    tokio::time::timeout(Duration::from_secs(240), async {
        while watch.status().attempts <= previous_attempt || watch.status().building {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert!(watch.status().error.is_none(), "{:?}", watch.status());
    std::fs::write(
        helper.join("src/lib.rs"),
        "pub const VERSION: &str = \"v7\";",
    )
    .unwrap();
    current(&root, "v7: hello world").await;
    watch.stop();
    watch.stopped().await;
    loader.unload("greeting").await.unwrap();
    assert!(root.lookup_service::<GreetingService>().is_err());
    assert!(
        root.query::<GreetingRequested>(EventRouting::Broadcast, "world".into())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read_to_string(cleanup).unwrap(), "v7");
    std::fs::write(&manifest, manifest_text).unwrap();
    std::fs::write(&watch_source, code.replace("\"v1\"", "\"v3\"")).unwrap();
    eprintln!("ordinary Plugin HMR, rollback and cleanup passed");
    // Exercise the same executable through named imports and the configuration
    // worker, including disabled installation (no transient service publication).
    let artifact = loader.build(&spec).await.unwrap();
    loader
        .register_module(
            "greeting-module".into(),
            cordis_loader::NativeModuleSpec {
                artifact,
                manifest: manifest.clone(),
                dependencies: vec![directory.join("greeting/src/plugin.rs")],
            },
        )
        .unwrap();
    let tree = loader.configuration().unwrap();
    let created = tree
        .create(
            0,
            None,
            0,
            cordis_rs::loader::ConfigNode::Plugin {
                id: "configured-greeting".into(),
                module: "greeting-module".into(),
                config: spec.config.clone(),
                disabled: true,
            },
        )
        .await
        .unwrap();
    assert!(root.lookup_service::<GreetingService>().is_err());
    let location = loader
        .module_catalog()
        .resolve_sync(&cordis_rs::loader::ModuleRequest::new(
            "greeting-module",
            directory.clone(),
        ))
        .unwrap();
    assert_eq!(location.manifest.unwrap(), manifest.canonicalize().unwrap());
    let enabled = tree
        .set_enabled(created.revision, "configured-greeting".into(), true)
        .await
        .unwrap();
    let configured_fiber = tree.live().fiber("configured-greeting").unwrap();
    let configured_entry = configured_fiber.entry().unwrap();
    assert_eq!(configured_entry.key(), "configured-greeting");
    assert_eq!(
        configured_entry.fiber().unwrap().id(),
        configured_fiber.id()
    );
    assert_eq!(
        configured_entry
            .metadata()
            .unwrap()
            .module
            .as_ref()
            .unwrap()
            .location
            .manifest
            .as_ref()
            .unwrap(),
        &manifest.canonicalize().unwrap()
    );
    current(&root, "v3: hello world").await;
    tree.remove(enabled.revision, "configured-greeting".into())
        .await
        .unwrap();
    assert!(configured_entry.loader().is_none());
    assert!(root.lookup_service::<GreetingService>().is_err());
    eprintln!(
        "MODULE_CONFIG_TREE_OK named native import, source manifest, disabled create, enable and removal"
    );
    // Import the source recipe itself: invalidating a source dependency must
    // compile current code rather than loading the previously built artifact.
    loader
        .register_source("source-greeting".into(), spec.clone())
        .unwrap();
    tree.create(
        tree.snapshot().revision,
        None,
        0,
        cordis_rs::loader::ConfigNode::Plugin {
            id: "source-greeting".into(),
            module: "source-greeting".into(),
            config: spec.config.clone(),
            disabled: false,
        },
    )
    .await
    .unwrap();
    current(&root, "v3: hello world").await;
    let source_path = directory.join("greeting/src/plugin.rs");
    let dependency = cordis_rs::loader::ModuleId {
        namespace: String::new(),
        id: source_path
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    };
    std::fs::write(&source_path, code.replace("\"v1\"", "\"v4\"")).unwrap();
    tree.reload_modules(vec![dependency.clone()]).await.unwrap();
    current(&root, "v4: hello world").await;
    std::fs::write(&source_path, "not Rust").unwrap();
    assert!(tree.reload_modules(vec![dependency.clone()]).await.is_err());
    current(&root, "v4: hello world").await;
    std::fs::write(&source_path, code.replace("\"v1\"", "\"v5\"")).unwrap();
    tree.reload_modules(vec![dependency]).await.unwrap();
    current(&root, "v5: hello world").await;
    tree.remove(tree.snapshot().revision, "source-greeting".into())
        .await
        .unwrap();
    std::fs::write(&source_path, code.replace("\"v1\"", "\"v3\"")).unwrap();
    eprintln!(
        "SOURCE_MODULE_HMR_OK source import, dependency rebuild, failed compile preservation and recovery"
    );
    // These contract and implementation crates did not exist when the host was
    // built. The consumer still uses the very same typed Core service API.
    let (provider, consumer) = novel_plugins(&directory);
    loader.load(&provider).await.unwrap();
    loader.load(&consumer).await.unwrap();
    current(&root, "novel-v1").await;
    let provider_source = directory.join("novel-provider/src/plugin.rs");
    let source = std::fs::read_to_string(&provider_source).unwrap();
    std::fs::write(&provider_source, source.replace("novel-v1", "novel-v2")).unwrap();
    loader.replace(&provider).await.unwrap();
    current(&root, "novel-v2").await;
    loader.unload(&consumer.id).await.unwrap();
    loader.unload(&provider.id).await.unwrap();
    eprintln!("new typed contract shared by two independently compiled plugins passed");
    loader.load(&spec).await.unwrap();
    std::fs::write(directory.join("reject-old-apply"), "reject").unwrap();
    let error = loader.replace(&failed).await.unwrap_err();
    assert!(error.message.contains("rollback failed"), "{error:?}");
    assert!(tree.live().get("greeting").is_none());
    std::fs::remove_file(directory.join("reject-old-apply")).unwrap();
    loader.load(&spec).await.unwrap();
    loader.unload("greeting").await.unwrap();
    // Two independent requests share the Cargo target, but never a wrapper DLL.
    let mut parallel = Vec::new();
    for label in ["parallel-a", "parallel-b"] {
        let package = directory.join(label);
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::write(
            package.join("Cargo.toml"),
            std::fs::read_to_string(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::copy(
            directory.join("greeting/src/lib.rs"),
            package.join("src/lib.rs"),
        )
        .unwrap();
        std::fs::write(
            package.join("src/plugin.rs"),
            code.replace("\"v1\"", &format!("\"{label}\"")),
        )
        .unwrap();
        let mut recipe = spec.clone();
        recipe.id = label.into();
        recipe.manifest = package.join("Cargo.toml");
        parallel.push(recipe);
    }
    let (a, b) = tokio::join!(loader.build(&parallel[0]), loader.build(&parallel[1]));
    for (recipe, artifact) in parallel.iter().zip([a.unwrap(), b.unwrap()]) {
        loader
            .register_module(
                recipe.id.clone(),
                cordis_loader::NativeModuleSpec {
                    artifact,
                    manifest: recipe.manifest.clone(),
                    dependencies: vec![],
                },
            )
            .unwrap();
        tree.create(
            tree.snapshot().revision,
            None,
            0,
            cordis_rs::loader::ConfigNode::Plugin {
                id: recipe.id.clone(),
                module: recipe.id.clone(),
                config: json!({"prefix":"checked"}),
                disabled: false,
            },
        )
        .await
        .unwrap();
        current(&root, &format!("{}: checked world", recipe.id)).await;
        tree.remove(tree.snapshot().revision, recipe.id.clone())
            .await
            .unwrap();
    }
    let before_cancel: std::collections::BTreeSet<_> =
        std::fs::read_dir(directory.join(".cordis-artifacts"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
    let cancelled_loader = loader.clone();
    let recipe = parallel[0].clone();
    let building = tokio::spawn(async move { cancelled_loader.build(&recipe).await });
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if std::fs::read_dir(directory.join(".cordis-artifacts"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .any(|path| !before_cancel.contains(&path) && path.join("bindings.tsv").exists())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    building.abort();
    assert!(building.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let after: std::collections::BTreeSet<_> =
                std::fs::read_dir(directory.join(".cordis-artifacts"))
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect();
            if after == before_cancel {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cancelled build retained its private snapshot");
    eprintln!(
        "REVIEW_NATIVE_OK include/path watches, failed rollback recovery and concurrent artifact identity"
    );
    let config_file = directory.join("cordis-plugins.json");
    std::fs::write(&config_file, "[]").unwrap();
    let directory_watch = loader.watch_directory().unwrap();
    std::fs::write(&config_file,serde_json::to_vec(&json!([{"id":"directory-greeting","manifest":"greeting/Cargo.toml","factory":"plugin","config":{"prefix":"directory"},"offline":true}])).unwrap()).unwrap();
    current(&root, "v3: directory world").await;
    std::fs::write(&config_file, "[]").unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while root.lookup_service::<GreetingService>().is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let foreign = tree
        .live()
        .insert(
            "foreign-directory",
            cordis_rs::PreparedPlugin::prepare(
                cordis_rs::sdk::FunctionPlugin::new("foreign", |_, _: std::sync::Arc<()>| async {
                    Ok::<_, std::convert::Infallible>(())
                }),
                (),
            )
            .unwrap(),
            false,
        )
        .await
        .unwrap();
    std::fs::write(&config_file, serde_json::to_vec(&json!([{"id":"foreign-directory","manifest":"greeting/Cargo.toml","config":{"prefix":"foreign"},"offline":true}])).unwrap()).unwrap();
    tokio::time::timeout(Duration::from_secs(240), async {
        while directory_watch.status().error.is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let attempt = directory_watch.status().attempts;
    std::fs::write(&config_file, "[]").unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while directory_watch.status().attempts == attempt {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        tree.live().get("foreign-directory").unwrap().revision,
        foreign.revision
    );
    directory_watch.stop();
    directory_watch.stopped().await;
    tree.live()
        .remove("foreign-directory", foreign.revision)
        .await
        .unwrap();
    assert_eq!(pid, std::process::id());
    let report = owner.dispose().await.unwrap();
    assert!(report.cleanup_failures.is_empty(), "{report:?}");
    assert!(runtime.snapshot().fibers.is_empty());
    println!(
        "UNIFIED_PLUGIN_HMR_OK pid={pid}: same Plugin source, typed services/events, configuration, old leases, rollback, compile failure and cleanup"
    );
}
