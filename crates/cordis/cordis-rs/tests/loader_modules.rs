#![cfg(feature = "loader")]
#[path = "support/loader_sources.rs"]
mod support;
use cordis_rs::loader::*;
use futures_util::future::BoxFuture;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use support::*;

#[tokio::test]
async fn imports_are_shared_namespaced_and_invalidate_reexports_and_cycles() {
    let directory = Directory::new();
    directory.write("entry.json", json!({"value":1,"dependencies":["dep.json"]}));
    directory.write("dep.json", json!({"value":2,"dependencies":["entry.json"]}));
    let sources = Sources::new(&directory);
    let catalog = ModuleCatalog::with_provider(Arc::new(sources.clone()));
    let (a, b) = tokio::join!(
        catalog.import_from(sources.request("entry.json")),
        catalog.import_from(sources.request("entry.json"))
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(sources.loads.lock().unwrap()["entry.json"], 1);
    assert_eq!(sources.loads.lock().unwrap()["dep.json"], 1);
    let separate = catalog
        .import_from(sources.request("entry.json").in_namespace("client"))
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&a, &separate));
    let affected = catalog.invalidate(&[sources.key("dep.json")]);
    assert_eq!(affected.len(), 2);
    assert_eq!(catalog.graph().len(), 2); // The client namespace is untouched.
    directory.module("dep.json", 3);
    let replacement = catalog
        .import_from(sources.request("entry.json"))
        .await
        .unwrap();
    assert!(replacement.snapshot.revision > a.snapshot.revision);
    assert_eq!(a.snapshot.dependencies, vec![sources.key("dep.json")]);
    assert!(a.exports.unwrap_exports().is_ok()); // Old objects remain valid data.
    assert_eq!(
        replacement.snapshot.location.manifest.as_ref().unwrap(),
        &directory.0.join("Cargo.toml")
    );
}

#[tokio::test]
async fn failed_import_can_retry_after_source_is_fixed() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let sources = Sources::new(&directory);
    let catalog = ModuleCatalog::with_provider(Arc::new(sources.clone()));
    std::fs::write(directory.0.join("entry.json"), "invalid source").unwrap();
    assert!(
        catalog
            .import_from(sources.request("entry.json"))
            .await
            .is_err()
    );
    directory.module("entry.json", 2);
    catalog
        .import_from(sources.request("entry.json"))
        .await
        .unwrap();
    assert_eq!(sources.loads.lock().unwrap()["entry.json"], 2);
}

struct Blocked {
    source: Sources,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    once: Arc<AtomicBool>,
}
impl ModuleProvider for Blocked {
    fn resolve(&self, request: &ModuleRequest) -> Result<ModuleLocation, ModuleError> {
        self.source.resolve(request)
    }
    fn load(
        &self,
        location: ModuleLocation,
    ) -> BoxFuture<'static, Result<ModuleDefinition, ModuleError>> {
        let started = self.started.clone();
        let release = self.release.clone();
        let once = self.once.clone();
        let future = self.source.load(location);
        Box::pin(async move {
            if once.swap(false, Ordering::SeqCst) {
                started.notify_one();
                release.notified().await;
            }
            future.await
        })
    }
}
#[tokio::test]
async fn invalidating_an_inflight_import_cannot_resurrect_it() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let source = Sources::new(&directory);
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let catalog = ModuleCatalog::with_provider(Arc::new(Blocked {
        source: source.clone(),
        started: started.clone(),
        release: release.clone(),
        once: Arc::new(AtomicBool::new(true)),
    }));
    let running = {
        let catalog = catalog.clone();
        let request = source.request("entry.json");
        tokio::spawn(async move { catalog.import_from(request).await })
    };
    started.notified().await;
    catalog.invalidate(&[source.key("entry.json")]);
    release.notify_one();
    assert!(running.await.unwrap().is_err());
    assert!(catalog.graph().is_empty());
    catalog
        .import_from(source.request("entry.json"))
        .await
        .unwrap();
    assert_eq!(catalog.graph().len(), 1);
}

struct Recursive {
    source: Sources,
    catalog: Arc<std::sync::Mutex<Option<ModuleCatalog>>>,
}
impl ModuleProvider for Recursive {
    fn resolve(&self, request: &ModuleRequest) -> Result<ModuleLocation, ModuleError> {
        self.source.resolve(request)
    }
    fn load(
        &self,
        location: ModuleLocation,
    ) -> BoxFuture<'static, Result<ModuleDefinition, ModuleError>> {
        let catalog = self.catalog.lock().unwrap().as_ref().unwrap().clone();
        Box::pin(async move {
            catalog
                .import_from(ModuleRequest::new(
                    location.key.id,
                    std::path::PathBuf::new(),
                ))
                .await?;
            unreachable!()
        })
    }
}
#[tokio::test]
async fn recursive_provider_import_is_rejected_instead_of_waiting_on_itself() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let source = Sources::new(&directory);
    let holder = Arc::new(std::sync::Mutex::new(None));
    let catalog = ModuleCatalog::with_provider(Arc::new(Recursive {
        source: source.clone(),
        catalog: holder.clone(),
    }));
    *holder.lock().unwrap() = Some(catalog.clone());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        catalog.import_from(source.request("entry.json")),
    )
    .await
    .unwrap();
    assert!(result.err().unwrap().to_string().contains("recursive"));
    holder.lock().unwrap().take();
}

#[tokio::test]
async fn invalidating_a_module_keeps_its_alias_resolvable_by_the_canonical_provider_name() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let sources = Sources::new(&directory);
    let catalog = ModuleCatalog::with_provider(Arc::new(sources.clone()));
    catalog
        .import_from(sources.request("entry.json"))
        .await
        .unwrap();
    catalog
        .alias("friendly", &sources.key("entry.json").id)
        .unwrap();
    catalog.invalidate(&[sources.key("entry.json")]);
    let module = catalog
        .import_from(sources.request("friendly"))
        .await
        .unwrap();
    assert_eq!(module.snapshot.location.key, sources.key("entry.json"));
    assert_eq!(sources.loads.lock().unwrap()["entry.json"], 2);
}

struct ReadBeforeGate {
    source: Sources,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    once: Arc<AtomicBool>,
}
impl ModuleProvider for ReadBeforeGate {
    fn resolve(&self, request: &ModuleRequest) -> Result<ModuleLocation, ModuleError> {
        self.source.resolve(request)
    }
    fn load(
        &self,
        location: ModuleLocation,
    ) -> BoxFuture<'static, Result<ModuleDefinition, ModuleError>> {
        let loaded = self.source.load(location);
        let entered = self.entered.clone();
        let release = self.release.clone();
        let once = self.once.clone();
        Box::pin(async move {
            let definition = loaded.await?;
            if once.swap(false, Ordering::SeqCst) {
                entered.notify_one();
                release.notified().await;
            }
            Ok(definition)
        })
    }
}
#[tokio::test]
async fn source_changes_after_the_provider_read_cannot_be_blessed_as_the_loaded_baseline() {
    let directory = Directory::new();
    directory.module("entry.json", 1);
    let source = Sources::new(&directory);
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let catalog = ModuleCatalog::with_provider(Arc::new(ReadBeforeGate {
        source: source.clone(),
        entered: entered.clone(),
        release: release.clone(),
        once: Arc::new(AtomicBool::new(true)),
    }));
    let importing = catalog.clone();
    let request = source.request("entry.json");
    let pending = tokio::spawn(async move { importing.import_from(request).await });
    tokio::time::timeout(std::time::Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    directory.module("entry.json", 2);
    release.notify_one();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), pending)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(catalog.graph().is_empty());
    catalog
        .import_from(source.request("entry.json"))
        .await
        .unwrap();
    assert_eq!(source.loads.lock().unwrap()["entry.json"], 2);
}
