use crate::PluginLoader;
use crate::{Error, Result};
use serde_json::Value;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::watch;

fn default_factory() -> String {
    "plugin".into()
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildSpec {
    pub id: String,
    pub manifest: PathBuf,
    #[serde(default = "default_factory")]
    pub factory: String,
    #[serde(default)]
    pub prepared_factory: bool,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub offline: bool,
}
#[derive(Clone, Debug, Default)]
pub struct WatchStatus {
    pub attempts: u64,
    pub loaded: Option<String>,
    pub error: Option<String>,
    pub building: bool,
}
pub struct WatchHandle {
    stop: watch::Sender<bool>,
    status: watch::Receiver<WatchStatus>,
    done: watch::Receiver<bool>,
    revision: std::sync::Arc<std::sync::Mutex<Option<u64>>>,
}
impl WatchHandle {
    pub fn status(&self) -> WatchStatus {
        self.status.borrow().clone()
    }
    pub async fn changed(&mut self) -> Result<WatchStatus> {
        self.status.changed().await.map_err(Error::new)?;
        Ok(self.status())
    }
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
    pub async fn stopped(&self) {
        let mut done = self.done.clone();
        let _ = done.wait_for(|done| *done).await;
    }
}
struct Finished(watch::Sender<bool>);
impl Drop for Finished {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}
fn fingerprint(root: &Path, hasher: &mut DefaultHasher) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            if !matches!(
                entry.file_name().to_str(),
                Some("target" | ".git" | ".cordis-build" | ".cordis-artifacts" | ".cordis-host")
            ) {
                fingerprint(&path, hasher)?;
            }
        } else if kind.is_file() && entry.file_name() != ".cordis-config.lock" {
            path.hash(hasher);
            std::fs::read(path)?.hash(hasher);
        }
    }
    Ok(())
}
async fn source_hash(roots: Vec<PathBuf>) -> Result<u64> {
    tokio::task::spawn_blocking(move || {
        let mut hasher = DefaultHasher::new();
        for root in roots {
            root.hash(&mut hasher);
            fingerprint(&root, &mut hasher)?;
        }
        Ok::<_, std::io::Error>(hasher.finish())
    })
    .await
    .map_err(Error::new)?
    .map_err(Error::new)
}
async fn source_roots(manifest: &Path, offline: bool) -> Result<Vec<PathBuf>> {
    let mut command = tokio::process::Command::new("cargo");
    command
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(manifest)
        .kill_on_drop(true);
    if offline {
        command.arg("--offline");
    }
    let output = command.output().await.map_err(Error::new)?;
    if !output.status.success() {
        return Err(Error::new(String::from_utf8_lossy(&output.stderr)));
    }
    let metadata: Value = serde_json::from_slice(&output.stdout).map_err(Error::new)?;
    let roots: std::collections::BTreeSet<_> = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| package["source"].is_null())
        .filter_map(|package| package["manifest_path"].as_str())
        .filter_map(|manifest| Path::new(manifest).parent().map(Path::to_owned))
        .collect();
    Ok(roots.into_iter().collect())
}
impl PluginLoader {
    pub fn watch_directory_owned(&self) -> Result<()> {
        let handle = self.watch_directory()?;
        let mut updates = handle.status.clone();
        self.scope
            .spawn_task(async move {
                let mut previous = WatchStatus::default();
                while updates.changed().await.is_ok() {
                    let current = updates.borrow_and_update().clone();
                    if current.error != previous.error
                        && let Some(error) = &current.error
                    {
                        eprintln!("Cordis plugins: {error}");
                    }
                    if current.loaded != previous.loaded {
                        eprintln!(
                            "Cordis plugins running: {}",
                            current.loaded.as_deref().unwrap_or("none")
                        );
                    }
                    previous = current;
                }
            })
            .map_err(Error::new)?;
        self.scope
            .defer("development plugin directory", move || async move {
                handle.stop();
                handle.stopped().await;
                Ok::<_, Error>(())
            })
            .map_err(Error::new)?;
        Ok(())
    }
    /// Polling watches content and handles editor rename/write patterns. Failed
    /// builds preserve the running version and retry after the next source edit.
    pub fn watch(&self, spec: BuildSpec) -> Result<WatchHandle> {
        let manifest = self.trusted_path(&spec.manifest)?;
        let source = manifest
            .parent()
            .ok_or_else(|| Error::new("manifest parent missing"))?
            .to_owned();
        let (stop, mut stopped) = watch::channel(false);
        let (status, receiver) = watch::channel(WatchStatus::default());
        let (done, completed) = watch::channel(false);
        let loader = self.clone();
        let revision = std::sync::Arc::new(std::sync::Mutex::new(None));
        let owned_revision = revision.clone();
        self.scope.spawn_task(async move {
            let _finished = Finished(done);
            let mut hash = None; let mut last = None; let mut loaded: Option<String> = loader.contains(&spec.id).then(|| spec.id.clone());
            let mut roots = source_roots(&manifest, spec.offline).await.unwrap_or_else(|_| vec![source.clone()]);
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            loop {
                tokio::select! { biased; _ = stopped.changed() => break, _ = interval.tick() => {} }
                let current = match source_hash(roots.clone()).await { Ok(hash) => hash, Err(error) => { status.send_modify(|s| s.error = Some(error.message)); continue; } };
                if hash == Some(current) || last != Some(current) { last = Some(current); continue; }
                hash = Some(current);
                status.send_modify(|s| { s.attempts += 1; s.building = true; });
                let builder = loader.builder();
                let built = tokio::select! { biased; _ = stopped.changed() => break, result = builder.build(&spec) => result };
                let result = match built {
                    Err(error) => Err(error),
                    Ok(built) => match &loaded {
                        Some(id) => loader.replace_built(id, &built.artifact, spec.config.clone()).await,
                        None => loader.load_built(&spec.id, &built.artifact, spec.config.clone()).await,
                    }
                };
                if let Ok(next) = source_roots(&manifest, spec.offline).await { roots = next; }
                match result {
                    Ok(entry) => { *owned_revision.lock().unwrap() = Some(entry.revision); loaded = Some(entry.key.to_string()); status.send_modify(|s| { s.loaded = loaded.clone(); s.error = None; s.building = false; }); }
                    Err(error) => { status.send_modify(|s| { s.error = Some(error.message); s.building = false; }); }
                }
            }
        }).map_err(Error::new)?;
        Ok(WatchHandle {
            stop,
            status: receiver,
            done: completed,
            revision,
        })
    }

    /// A running Agent discovers additions/removals through cordis-plugins.json.
    /// Each entry names a plugin crate, binary, expected ID and configuration.
    pub fn watch_directory(&self) -> Result<WatchHandle> {
        let (stop, mut stopped) = watch::channel(false);
        let (status, receiver) = watch::channel(WatchStatus::default());
        let (done, completed) = watch::channel(false);
        let loader = self.clone();
        self.scope.spawn_task(async move {
            let _finished = Finished(done);
            let mut entries: std::collections::BTreeMap<String, (BuildSpec, WatchHandle)> = std::collections::BTreeMap::new();
            let mut accepted = Vec::new();
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            loop {
                tokio::select! { biased; _ = stopped.changed() => break, _ = interval.tick() => {} }
                let path = loader.root.join("cordis-plugins.json");
                let contents = match tokio::fs::read(&path).await {
                    Ok(bytes) => bytes,
                    Err(error) => { status.send_modify(|s| s.error = Some(error.to_string())); continue; }
                };
                if contents == accepted {
                    let errors: Vec<_> = entries.values().filter_map(|(_, handle)| handle.status().error).collect();
                    let loaded = entries.values().filter_map(|(_, handle)| handle.status().loaded).collect::<Vec<_>>().join(", ");
                    status.send_modify(|s| { s.error = (!errors.is_empty()).then(|| errors.join("\n")); s.loaded = (!loaded.is_empty()).then_some(loaded); }); continue;
                }
                let parsed = (|| {
                    let specs: Vec<BuildSpec> = serde_json::from_slice(&contents).map_err(Error::new)?;
                    if specs.len() > 128 { return Err(Error::new("too many development plugins")); }
                    let mut next = std::collections::BTreeMap::new();
                    for mut spec in specs {
                        if spec.id.is_empty() || next.contains_key(&spec.id) { return Err(Error::new("duplicate or empty plugin ID")); }
                        if spec.manifest.is_relative() { spec.manifest = loader.root.join(&spec.manifest); }
                        spec.manifest = loader.trusted_path(&spec.manifest)?;
                        next.insert(spec.id.clone(), spec);
                    }
                    Ok(next)
                })();
                let next = match parsed { Ok(next) => next, Err(error) => { status.send_modify(|s| s.error = Some(error.message)); continue; } };
                let mut failure = None;
                for id in entries.keys().cloned().collect::<Vec<_>>() {
                    let (old, handle) = entries.get(&id).unwrap();
                    if next.get(&id) == Some(old) { continue; }
                    handle.stop(); handle.stopped().await;
                    let revision = *handle.revision.lock().unwrap();
                    entries.remove(&id);
                    if !next.contains_key(&id) && let Some(revision) = revision
                        && let Err(error) = loader.unload_revision(&id, revision).await { failure = Some(error.message); }
                }
                for (id, spec) in next {
                    if entries.contains_key(&id) { continue; }
                    match loader.watch(spec.clone()) {
                        Ok(handle) => { entries.insert(id, (spec, handle)); }
                        Err(error) => failure = Some(error.message),
                    }
                }
                if failure.is_none() { accepted = contents; }
                status.send_modify(|s| { s.attempts += 1; s.error = failure; });
            }
            for (_, (_, handle)) in entries { handle.stop(); handle.stopped().await; }
        }).map_err(Error::new)?;
        Ok(WatchHandle {
            stop,
            status: receiver,
            done: completed,
            revision: Default::default(),
        })
    }
}
