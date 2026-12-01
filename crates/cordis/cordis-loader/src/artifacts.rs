//! Bind compilation to the running host's actual Rust artifacts, not a second
//! Cargo build of the same nominal Core package. Required for native TypeIds.
use crate::{Error, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone)]
struct Library {
    name: String,
    version: Option<String>,
    path: PathBuf,
    source: Option<(PathBuf, String)>,
}
pub(crate) struct ArtifactCatalog {
    root: PathBuf,
    libraries: Mutex<BTreeMap<(String, Option<String>), Library>>,
    directories: Mutex<BTreeSet<PathBuf>>,
}
struct Fingerprint {
    name: String,
    hash: u64,
    metadata: Value,
    out: PathBuf,
    artifact_id: String,
}
fn digest(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).map_err(Error::new)?;
    let mut hash = Sha256::new();
    let mut bytes = [0; 65536];
    loop {
        let read = file.read(&mut bytes).map_err(Error::new)?;
        if read == 0 {
            break;
        }
        hash.update(&bytes[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn walk(path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    if !path.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(path).map_err(Error::new)? {
        let entry = entry.map_err(Error::new)?;
        let name = entry.file_name();
        if entry.file_type().map_err(Error::new)?.is_dir() {
            if !matches!(
                name.to_str(),
                Some("out" | "incremental" | "target" | ".git")
            ) {
                walk(&entry.path(), files)?;
            }
        } else {
            files.push(entry.path());
        }
    }
    Ok(())
}
fn fingerprints(profile: &Path) -> Result<Vec<Fingerprint>> {
    let mut files = Vec::new();
    walk(&profile.join("build"), &mut files)?;
    walk(&profile.join(".fingerprint"), &mut files)?;
    let mut result = Vec::new();
    for path in files {
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|x| x.to_str()) else {
            continue;
        };
        if !name.starts_with("lib-")
            && !name.starts_with("bin-")
            && !name.starts_with("example-")
            && !name.starts_with("test-")
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path.with_extension("")) else {
            continue;
        };
        let Ok(bytes) = u64::from_str_radix(text.trim(), 16) else {
            continue;
        };
        let metadata = serde_json::from_slice(&std::fs::read(&path).map_err(Error::new)?)
            .map_err(Error::new)?;
        let parent = path.parent().unwrap();
        let artifact_id = if parent.file_name().and_then(|x| x.to_str()) == Some("fingerprint") {
            parent
                .parent()
                .and_then(Path::file_name)
                .and_then(|x| x.to_str())
                .unwrap_or("")
        } else {
            parent
                .file_name()
                .and_then(|x| x.to_str())
                .and_then(|name| name.rsplit_once('-').map(|(_, hash)| hash))
                .unwrap_or("")
        }
        .to_owned();
        let out = if parent.file_name().and_then(|x| x.to_str()) == Some("fingerprint") {
            parent.parent().unwrap().join("out")
        } else {
            profile.join("deps")
        };
        result.push(Fingerprint {
            name: name.into(),
            hash: bytes.swap_bytes(),
            metadata,
            out,
            artifact_id,
        });
    }
    Ok(result)
}
fn versions(lock: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let mut result: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Some(data) = std::fs::read_to_string(lock)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
    else {
        return result;
    };
    if let Some(packages) = data.get("package").and_then(toml::Value::as_array) {
        for package in packages {
            if let (Some(name), Some(version)) = (
                package.get("name").and_then(toml::Value::as_str),
                package.get("version").and_then(toml::Value::as_str),
            ) {
                result
                    .entry(name.replace('-', "_"))
                    .or_default()
                    .insert(version.into());
            }
        }
    }
    result
}
fn crate_artifact(out: &Path, name: &str, artifact_id: &str) -> Option<PathBuf> {
    let mut files = std::fs::read_dir(out)
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    files.sort();
    for extension in if name == "cordis_rs" {
        vec!["dll", "so", "dylib"]
    } else {
        vec!["rlib", "dll", "so", "dylib"]
    } {
        if let Some(path) = files.iter().find(|path| {
            let stem = path.file_stem().unwrap().to_string_lossy();
            path.extension().and_then(|x| x.to_str()) == Some(extension)
                && (stem == format!("{name}-{artifact_id}")
                    || stem == format!("lib{name}-{artifact_id}"))
        }) {
            return Some(path.clone());
        }
    }
    None
}
fn source_hash(root: &Path) -> Result<String> {
    let mut files = Vec::new();
    walk(root, &mut files)?;
    files.sort();
    let mut hash = Sha256::new();
    for path in files {
        if matches!(
            path.extension().and_then(|x| x.to_str()),
            Some("rs" | "toml" | "proto")
        ) {
            hash.update(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .as_bytes(),
            );
            hash.update(std::fs::read(path).map_err(Error::new)?);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}
impl ArtifactCatalog {
    pub fn capture(root: &Path, host_lock: Option<&Path>) -> Result<Self> {
        let runtime = crate::native::runtime_library()?;
        let profile = runtime
            .parent()
            .ok_or_else(|| Error::new("native runtime path has no parent"))?;
        // Cargo can put a dylib directly in deps, or beside the binary.
        let profile = if profile.file_name().and_then(|x| x.to_str()) == Some("deps") {
            profile.parent().unwrap()
        } else {
            profile
        };
        let records = fingerprints(profile)?;
        let executable = std::env::current_exe().map_err(Error::new)?;
        let expected = digest(&executable)?;
        let host=records.iter().find(|record|{let candidate=record.out.join(executable.file_name().unwrap());candidate.is_file()&&digest(&candidate).is_ok_and(|hash|hash==expected)}).ok_or_else(||Error::new("native HMR needs the host's Cargo build artifacts or a packaged artifact manifest"))?;
        let mut pending = vec![host];
        let mut selected = BTreeMap::new();
        let mut seen = BTreeSet::new();
        while let Some(record) = pending.pop() {
            if !seen.insert((record.name.clone(), record.hash)) {
                continue;
            }
            if let Some(deps) = record.metadata["deps"].as_array() {
                for dep in deps {
                    let (Some(name), Some(hash)) = (dep[1].as_str(), dep[3].as_u64()) else {
                        continue;
                    };
                    if name == "build_script_build" {
                        continue;
                    }
                    if let Some(found) = records
                        .iter()
                        .find(|item| item.name == format!("lib-{name}") && item.hash == hash)
                    {
                        pending.push(found);
                        if let Some(path) = if name == "cordis_rs" {
                            Some(runtime.clone())
                        } else {
                            crate_artifact(&found.out, name, &found.artifact_id)
                        } {
                            selected.insert((name.to_owned(), found.hash), path);
                        }
                    }
                }
            }
        }
        if !selected.keys().any(|(name, _)| name == "cordis_rs") {
            return Err(Error::new("running host Core artifact was not found"));
        }
        let directory = root.join(".cordis-host").join(&expected[..16]);
        std::fs::create_dir_all(&directory).map_err(Error::new)?;
        let host_versions = host_lock.map(versions).unwrap_or_default();
        let mut libraries = BTreeMap::new();
        let mut directories = BTreeSet::new();
        for ((name, _), path) in selected {
            let copied = Self::freeze(&directory, &name, &path)?;
            directories.insert(copied.parent().unwrap().to_owned());
            let version = host_versions
                .get(&name)
                .filter(|values| values.len() == 1)
                .and_then(|values| values.first())
                .cloned();
            libraries.insert(
                (name.clone(), version.clone()),
                Library {
                    name,
                    version,
                    path: copied,
                    source: None,
                },
            );
        }
        Ok(Self {
            root: directory,
            libraries: Mutex::new(libraries),
            directories: Mutex::new(directories),
        })
    }
    fn freeze(root: &Path, name: &str, path: &Path) -> Result<PathBuf> {
        // One search directory prevents Windows' 32K command-line limit when
        // the Agent has hundreds of dependencies. Rust artifact filenames
        // carry crate metadata; reject any conflicting filename explicitly.
        let directory = root.join("lib");
        std::fs::create_dir_all(&directory).map_err(Error::new)?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("freeze.lock"))
            .map_err(Error::new)?;
        lock.lock().map_err(Error::new)?;
        let stem = path.file_stem().unwrap().to_string_lossy();
        let stem = stem.strip_prefix("lib").unwrap_or(&stem);
        let family = format!("{stem}.");
        for entry in std::fs::read_dir(path.parent().unwrap()).map_err(Error::new)? {
            let path = entry.map_err(Error::new)?.path();
            let filename = path.file_name().unwrap().to_string_lossy();
            if path.is_file()
                && filename
                    .strip_prefix("lib")
                    .unwrap_or(&filename)
                    .starts_with(&family)
                && matches!(
                    path.extension().and_then(|x| x.to_str()),
                    Some("rlib" | "rmeta" | "dll" | "lib" | "so" | "dylib")
                )
            {
                let to = directory.join(path.file_name().unwrap());
                if to.exists() && digest(&to)? != digest(&path)? {
                    return Err(Error::new(format!(
                        "conflicting frozen artifact for {name}: {}",
                        to.display()
                    )));
                }
                if !to.exists() {
                    std::fs::copy(&path, to).map_err(Error::new)?;
                }
            }
        }
        Ok(directory.join(path.file_name().unwrap()))
    }
    pub fn bindings(&self, lock: &Path, path: &Path) -> Result<()> {
        let resolved = versions(lock);
        let libraries = self.libraries.lock().unwrap();
        let mut text = String::new();
        for library in libraries.values() {
            if library.name != "cordis_rs"
                && library.name != "cordis_loader"
                && !library.version.as_ref().is_some_and(|version| {
                    resolved
                        .get(&library.name)
                        .is_some_and(|versions| versions.len() == 1 && versions.contains(version))
                })
            {
                continue;
            }
            if let Some((source, expected)) = &library.source
                && source_hash(source)? != *expected
            {
                return Err(Error::new(format!(
                    "shared contract {} changed without rebuilding its consumers; publish a new contract version",
                    library.name
                )));
            }
            let name = &library.name;
            let file = library.path.to_string_lossy();
            if file.contains(['\n', '\t']) {
                return Err(Error::new("unsupported artifact path"));
            }
            text.push_str(&format!("{name}\t{file}\n"));
        }
        for directory in self.directories.lock().unwrap().iter() {
            let path = directory.to_string_lossy();
            if path.contains(['\n', '\t']) {
                return Err(Error::new("unsupported artifact path"));
            }
            text.push_str(&format!("@dir\t{path}\n"));
        }
        std::fs::write(path, text).map_err(Error::new)
    }
    pub fn add_contracts(&self, messages: &str, metadata: &Value) -> Result<()> {
        for line in messages.lines() {
            let Ok(message) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if message["reason"] != "compiler-artifact" {
                continue;
            }
            let Some(package) = metadata["packages"].as_array().and_then(|packages| {
                packages
                    .iter()
                    .find(|package| package["id"] == message["package_id"])
            }) else {
                continue;
            };
            let name = message["target"]["name"].as_str().unwrap_or("");
            let manifest = package["manifest_path"]
                .as_str()
                .map(PathBuf::from)
                .ok_or_else(|| Error::new("contract manifest missing"))?;
            let shared = package["metadata"]["cordis"]["contract"] == true
                || package["name"]
                    .as_str()
                    .is_some_and(|name| name.ends_with("-contracts"))
                || manifest
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == "contracts");
            let version = package["version"].as_str().map(str::to_owned);
            let key = (name.to_owned(), version.clone());
            if !shared || self.libraries.lock().unwrap().contains_key(&key) {
                continue;
            }
            let Some(path) = message["filenames"]
                .as_array()
                .and_then(|files| {
                    files
                        .iter()
                        .filter_map(Value::as_str)
                        .find(|path| path.ends_with(".rlib"))
                })
                .map(PathBuf::from)
            else {
                continue;
            };
            let source = manifest.parent().unwrap().to_owned();
            let source_hash = source_hash(&source)?;
            let copied = Self::freeze(&self.root, name, &path)?;
            self.directories
                .lock()
                .unwrap()
                .insert(copied.parent().unwrap().to_owned());
            self.libraries.lock().unwrap().insert(
                key,
                Library {
                    name: name.into(),
                    version,
                    path: copied,
                    source: Some((source, source_hash)),
                },
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/artifacts.rs"]
mod tests;
