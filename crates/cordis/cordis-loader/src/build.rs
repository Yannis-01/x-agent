use crate::{BuildSpec, Error, PluginLoader, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
static BUILD: AtomicU64 = AtomicU64::new(1);
fn cargo_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix("\\\\?\\UNC\\") {
        return format!("//{}", unc.replace('\\', "/"));
    }
    text.strip_prefix("\\\\?\\")
        .unwrap_or(&text)
        .replace('\\', "/")
}
fn workspace(path: &Path) -> Option<(PathBuf, toml::Value)> {
    for directory in path.ancestors() {
        let manifest = directory.join("Cargo.toml");
        let Ok(text) = std::fs::read_to_string(manifest) else {
            continue;
        };
        let Ok(document) = toml::from_str::<toml::Value>(&text) else {
            continue;
        };
        if document.get("workspace").is_some() {
            return Some((directory.to_owned(), document));
        }
    }
    None
}
pub(crate) fn host_lock(manifest: Option<&Path>) -> Option<PathBuf> {
    workspace(
        manifest
            .and_then(Path::parent)
            .unwrap_or(Path::new(env!("CARGO_MANIFEST_DIR"))),
    )
    .map(|(root, _)| root.join("Cargo.lock"))
    .filter(|path| path.is_file())
}
async fn compiler_adapter(root: &Path) -> Result<PathBuf> {
    let source = include_str!("../assets/compiler_shim.rs");
    let hash = format!("{:x}", Sha256::digest(source));
    let directory = root.join(".cordis-build/tooling").join(&hash[..16]);
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(Error::new)?;
    let executable = directory.join(format!("cordis-rustc{}", std::env::consts::EXE_SUFFIX));
    if executable.is_file() {
        return Ok(executable);
    }
    let input = directory.join("main.rs");
    tokio::fs::write(&input, source).await.map_err(Error::new)?;
    let output = tokio::process::Command::new("rustc")
        .arg("--edition=2024")
        .arg(&input)
        .arg("-o")
        .arg(&executable)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(Error::new)?;
    if !output.status.success() {
        return Err(Error::new(String::from_utf8_lossy(&output.stderr)));
    }
    Ok(executable)
}
fn inherit_dependencies(
    table: &mut toml::Value,
    defaults: &toml::Value,
    base: &Path,
) -> Result<()> {
    for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = table.get_mut(kind).and_then(toml::Value::as_table_mut) {
            for (name, local) in deps.iter_mut() {
                if local.get("workspace").and_then(toml::Value::as_bool) != Some(true) {
                    continue;
                }
                let original = local.clone();
                let default = defaults
                    .get("dependencies")
                    .and_then(|table| table.get(name))
                    .cloned()
                    .ok_or_else(|| Error::new(format!("workspace dependency {name} is missing")))?;
                let mut merged = if let toml::Value::String(version) = default {
                    toml::Value::Table(
                        [("version".into(), toml::Value::String(version))]
                            .into_iter()
                            .collect(),
                    )
                } else {
                    default
                };
                if let Some(path) = merged.get_mut("path")
                    && let Some(relative) = path.as_str()
                {
                    *path = toml::Value::String(cargo_path(&base.join(relative)));
                }
                for (key, value) in original.as_table().unwrap() {
                    if key == "workspace" {
                        continue;
                    }
                    if key == "features"
                        && let Some(features) =
                            merged.get_mut(key).and_then(toml::Value::as_array_mut)
                    {
                        for feature in value
                            .as_array()
                            .ok_or_else(|| Error::new("dependency features must be an array"))?
                        {
                            if !features.contains(feature) {
                                features.push(feature.clone());
                            }
                        }
                    } else {
                        merged
                            .as_table_mut()
                            .unwrap()
                            .insert(key.clone(), value.clone());
                    }
                }
                *local = merged;
            }
        }
    }
    if let Some(targets) = table.get_mut("target").and_then(toml::Value::as_table_mut) {
        for (_, target) in targets.iter_mut() {
            inherit_dependencies(target, defaults, base)?;
        }
    }
    Ok(())
}
fn tree(path: &Path, into: &Path) -> Result<()> {
    std::fs::create_dir_all(into).map_err(Error::new)?;
    for entry in std::fs::read_dir(path).map_err(Error::new)? {
        let entry = entry.map_err(Error::new)?;
        let kind = entry.file_type().map_err(Error::new)?;
        if kind.is_symlink() {
            return Err(Error::new(
                "plugin source snapshot does not accept symlinks",
            ));
        }
        let name = entry.file_name();
        if kind.is_dir() {
            if !matches!(
                name.to_str(),
                Some("target" | ".git" | ".cordis-build" | ".cordis-artifacts" | ".cordis-host")
            ) {
                tree(&entry.path(), &into.join(name))?;
            }
        } else {
            std::fs::copy(entry.path(), into.join(name)).map_err(Error::new)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/build.rs"]
mod tests;
fn absolute_dependencies(table: &mut toml::Value, base: &Path) {
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(dependencies) = table.get_mut(key).and_then(toml::Value::as_table_mut) {
            for (_, value) in dependencies.iter_mut() {
                if let Some(path) = value.get_mut("path")
                    && let Some(relative) = path.as_str()
                {
                    *path = toml::Value::String(cargo_path(&base.join(relative)));
                }
            }
        }
    }
    if let Some(targets) = table.get_mut("target").and_then(toml::Value::as_table_mut) {
        for (_, target) in targets.iter_mut() {
            absolute_dependencies(target, base);
        }
    }
}
#[derive(Clone)]
pub(crate) struct Builder {
    root: PathBuf,
    host_manifest: Option<PathBuf>,
    artifacts: std::sync::Arc<crate::artifacts::ArtifactCatalog>,
}
pub(crate) struct BuiltModule {
    pub artifact: PathBuf,
    pub sources: Vec<PathBuf>,
}
impl Builder {
    pub(crate) fn new(
        root: PathBuf,
        host_manifest: Option<PathBuf>,
        artifacts: std::sync::Arc<crate::artifacts::ArtifactCatalog>,
    ) -> Self {
        Self {
            root,
            host_manifest,
            artifacts,
        }
    }
    fn trusted_path(&self, path: &Path) -> Result<PathBuf> {
        let path = path.canonicalize().map_err(Error::new)?;
        if !path.starts_with(&self.root) {
            return Err(Error::new(
                "plugin source is outside the trusted development directory",
            ));
        }
        Ok(path)
    }
    /// Build a normal library plugin. The host generates every module ABI detail.
    pub(crate) async fn build(&self, spec: &BuildSpec) -> Result<BuiltModule> {
        let manifest = self.trusted_path(&spec.manifest)?;
        if spec.id.is_empty() || spec.id.len() > 192 {
            return Err(Error::new("invalid plugin ID"));
        }
        if spec.factory.is_empty()
            || !spec.factory.split("::").all(|word| {
                !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        {
            return Err(Error::new("factory must be a Rust function path"));
        }
        let base = manifest
            .parent()
            .ok_or_else(|| Error::new("plugin manifest parent missing"))?
            .to_owned();
        let revision = format!(
            "{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(Error::new)?
                .as_nanos(),
            BUILD.fetch_add(1, Ordering::Relaxed)
        );
        let directory = self.root.join(".cordis-artifacts").join(&revision);
        let snapshot = directory.join("implementation");
        let mut package: toml::Value =
            toml::from_str(&std::fs::read_to_string(&manifest).map_err(Error::new)?)
                .map_err(Error::new)?;
        let original = package["package"]["name"]
            .as_str()
            .ok_or_else(|| Error::new("plugin package name missing"))?
            .to_owned();
        let saved = package.clone();
        if let Some((directory, document)) = workspace(&base) {
            let defaults = &document["workspace"];
            if let Some(props) = package
                .get_mut("package")
                .and_then(toml::Value::as_table_mut)
            {
                for (name, value) in props.iter_mut() {
                    if value.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                        *value = defaults
                            .get("package")
                            .and_then(|table| table.get(name))
                            .cloned()
                            .ok_or_else(|| {
                                Error::new(format!("inherited package field {name} missing"))
                            })?;
                    }
                }
            }
            inherit_dependencies(&mut package, defaults, &directory)?;
            if package
                .get("lints")
                .and_then(|value| value.get("workspace"))
                .and_then(toml::Value::as_bool)
                == Some(true)
            {
                package["lints"] = defaults
                    .get("lints")
                    .cloned()
                    .ok_or_else(|| Error::new("workspace lints are missing"))?;
            }
        }
        tokio::task::spawn_blocking({
            let base = base.clone();
            let snapshot = snapshot.clone();
            move || tree(&base, &snapshot)
        })
        .await
        .map_err(Error::new)??;
        // Separate implementation TypeIds across code generations. Public
        // services/events must come from unchanged shared contract crates.
        package["package"]["version"] =
            toml::Value::String(format!("0.0.0+cordis.{}", revision.replace('-', ".")));
        package
            .as_table_mut()
            .unwrap()
            .insert("workspace".into(), toml::Value::Table(Default::default()));
        absolute_dependencies(&mut package, &base);
        std::fs::write(
            snapshot.join("Cargo.toml"),
            toml::to_string(&package).map_err(Error::new)?,
        )
        .map_err(Error::new)?;
        let wrapper = directory.join("entry");
        tokio::fs::create_dir_all(wrapper.join("src"))
            .await
            .map_err(Error::new)?;
        let loader = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut dependencies = toml::map::Map::new();
        let path_dep = |path: &Path| {
            toml::Value::Table(
                [("path".into(), toml::Value::String(cargo_path(path)))]
                    .into_iter()
                    .collect(),
            )
        };
        let mut implementation = path_dep(&snapshot);
        implementation
            .as_table_mut()
            .unwrap()
            .insert("package".into(), toml::Value::String(original));
        dependencies.insert("implementation".into(), implementation);
        dependencies.insert("cordis-loader".into(), path_dep(loader));
        let wrapper_manifest = toml::Value::Table(
            [
                ("workspace".into(), toml::Value::Table(Default::default())),
                (
                    "package".into(),
                    toml::Value::Table(
                        [
                            (
                                "name".into(),
                                toml::Value::String("cordis-generated-entry".into()),
                            ),
                            ("version".into(), toml::Value::String("0.1.0".into())),
                            ("edition".into(), toml::Value::String("2024".into())),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                ),
                (
                    "lib".into(),
                    toml::Value::Table(
                        [(
                            "crate-type".into(),
                            toml::Value::Array(vec![toml::Value::String("dylib".into())]),
                        )]
                        .into_iter()
                        .collect(),
                    ),
                ),
                ("dependencies".into(), toml::Value::Table(dependencies)),
            ]
            .into_iter()
            .collect(),
        );
        tokio::fs::write(
            wrapper.join("Cargo.toml"),
            toml::to_string(&wrapper_manifest).map_err(Error::new)?,
        )
        .await
        .map_err(Error::new)?;
        let host_base = self
            .host_manifest
            .as_ref()
            .and_then(|path| path.parent())
            .unwrap_or(loader);
        if let Some((host_root, _)) = workspace(host_base)
            && host_root.join("Cargo.lock").is_file()
        {
            tokio::fs::copy(host_root.join("Cargo.lock"), wrapper.join("Cargo.lock"))
                .await
                .map_err(Error::new)?;
        }
        let factory = if spec.prepared_factory {
            format!(
                "Ok(cordis_loader::__private::prepared(implementation::{}(text).map_err(|error| error.to_string())?))",
                spec.factory
            )
        } else {
            format!(
                "cordis_loader::__private::prepare(implementation::{}(), text)",
                spec.factory
            )
        };
        let source = format!(
            r#"fn prepare(text:&str)->Result<cordis_loader::__private::Prepared,String>{{{factory}}}
#[unsafe(no_mangle)] pub extern "C" fn cordis_plugin_module_v1()->cordis_loader::__private::Header{{cordis_loader::__private::header(prepare)}}
"#
        );
        tokio::fs::write(wrapper.join("src/lib.rs"), source)
            .await
            .map_err(Error::new)?;
        let mut metadata = tokio::process::Command::new("cargo");
        metadata
            .arg("metadata")
            .arg("--manifest-path")
            .arg(wrapper.join("Cargo.toml"))
            .arg("--format-version=1");
        if spec.offline {
            metadata.arg("--offline");
        }
        let resolved = metadata
            .kill_on_drop(true)
            .output()
            .await
            .map_err(Error::new)?;
        if !resolved.status.success() {
            return Err(Error::new(String::from_utf8_lossy(&resolved.stderr)));
        }
        let metadata: Value = serde_json::from_slice(&resolved.stdout).map_err(Error::new)?;
        let bindings = directory.join("bindings.tsv");
        self.artifacts
            .bindings(&wrapper.join("Cargo.lock"), &bindings)?;
        let adapter = compiler_adapter(&self.root).await?;
        let mut command = tokio::process::Command::new("cargo");
        command
            .arg("rustc")
            .arg("--manifest-path")
            .arg(wrapper.join("Cargo.toml"))
            .arg("--lib")
            .arg("--message-format=json-render-diagnostics")
            .arg("--target-dir")
            .arg(self.root.join(".cordis-build"));
        if spec.offline {
            command.arg("--offline");
        }
        if let Some(original) = std::env::var_os("RUSTC_WRAPPER") {
            command.env("CORDIS_ORIGINAL_RUSTC_WRAPPER", original);
        }
        command
            .env("RUSTC_WRAPPER", adapter)
            .env("CORDIS_NATIVE_BINDINGS", &bindings)
            .env("CORDIS_NATIVE_GENERATION", &revision);
        command
            .arg("--")
            .arg("-C")
            .arg("prefer-dynamic")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let output = tokio::time::timeout(Duration::from_secs(240), command.output())
            .await
            .map_err(|_| Error::new("plugin build timed out"))?
            .map_err(Error::new)?;
        if !output.status.success() {
            let mut diagnostics: String = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter_map(|message| message["message"]["rendered"].as_str().map(str::to_owned))
                .collect();
            diagnostics.push_str(&String::from_utf8_lossy(&output.stderr));
            return Err(Error::new(
                diagnostics.chars().take(16000).collect::<String>(),
            ));
        }
        self.artifacts
            .add_contracts(&String::from_utf8_lossy(&output.stdout), &metadata)?;
        let artifact = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|message| {
                message["reason"] == "compiler-artifact"
                    && message["target"]["name"] == "cordis_generated_entry"
            })
            .find_map(|message| {
                message["filenames"].as_array().and_then(|files| {
                    files
                        .iter()
                        .filter_map(Value::as_str)
                        .find(|path| {
                            matches!(
                                Path::new(path).extension().and_then(|value| value.to_str()),
                                Some("dll" | "so" | "dylib")
                            )
                        })
                        .map(PathBuf::from)
                })
            })
            .ok_or_else(|| Error::new("cargo did not report the generated module"))?;
        let copied = directory.join(artifact.file_name().unwrap());
        tokio::fs::copy(artifact, &copied)
            .await
            .map_err(Error::new)?;
        let mut digest = Sha256::new();
        digest.update(toml::to_string(&saved).map_err(Error::new)?);
        tokio::fs::write(directory.join("build.json"),serde_json::to_vec_pretty(&serde_json::json!({"implementation":manifest,"revision":revision,"artifact":copied,"input_manifest_sha256":format!("{:x}",digest.finalize())})).map_err(Error::new)?).await.map_err(Error::new)?;
        fn collect(path: &Path, output: &mut std::collections::BTreeSet<PathBuf>) -> Result<()> {
            if path.is_dir() {
                if matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("target" | ".git" | ".cordis-artifacts" | ".cordis-build")
                ) {
                    return Ok(());
                }
                for child in std::fs::read_dir(path).map_err(Error::new)? {
                    let child = child.map_err(Error::new)?;
                    if child.file_type().map_err(Error::new)?.is_symlink() {
                        return Err(Error::new("module dependency sources cannot be symlinks"));
                    }
                    collect(&child.path(), output)?;
                }
            } else if path.extension().is_some_and(|extension| extension == "rs")
                || matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("Cargo.toml" | "Cargo.lock")
                )
            {
                output.insert(path.canonicalize().map_err(Error::new)?);
            }
            Ok(())
        }
        let mut sources = std::collections::BTreeSet::new();
        collect(&base, &mut sources)?;
        for package in metadata["packages"].as_array().into_iter().flatten() {
            let Some(path) = package["manifest_path"].as_str().map(PathBuf::from) else {
                continue;
            };
            let Some(parent) = path.parent() else {
                continue;
            };
            let parent = parent.canonicalize().map_err(Error::new)?;
            if parent.starts_with(&self.root)
                && !parent
                    .components()
                    .any(|part| part.as_os_str() == ".cordis-artifacts")
            {
                collect(&parent, &mut sources)?;
            }
        }
        Ok(BuiltModule {
            artifact: copied,
            sources: sources.into_iter().collect(),
        })
    }
}
impl PluginLoader {
    pub async fn build(&self, spec: &BuildSpec) -> Result<PathBuf> {
        self.builder().build(spec).await.map(|built| built.artifact)
    }
    pub(crate) fn builder(&self) -> Builder {
        Builder::new(
            self.root.clone(),
            self.host_manifest.clone(),
            self.artifacts.clone(),
        )
    }
}
