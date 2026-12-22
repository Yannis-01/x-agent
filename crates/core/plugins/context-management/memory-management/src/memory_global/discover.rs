//! Managed and user global memory discovery.

use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
};

use context_management_contracts::memory::{MemoryFileInfo, MemoryType};

use crate::memory_global::{
    config::MemoryGlobalConfig,
    frontmatter::{parse_frontmatter, processed_content},
};
use crate::memory_workspace::instructions::{
    compat_instruction_files, compat_rule_dir, layer_instruction_files, layer_rule_dirs,
};

/// Lexically normalize a path without touching disk.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    parts.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => parts.push(component),
            },
            other => parts.push(other),
        }
    }
    let mut output = PathBuf::new();
    for part in parts {
        output.push(part.as_os_str());
    }
    if output.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        output
    }
}

pub(crate) fn path_key(path: &Path) -> String {
    let normalized = normalize_path(path);
    let mut raw = normalized.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            raw = format!(r"\\{rest}");
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            raw = rest.to_owned();
        }
    }
    let text = raw.replace('\\', "/");
    let trimmed = text.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn within_directory(path: &Path, directory: &Path) -> bool {
    let key = path_key(path);
    let root = path_key(directory);
    !root.is_empty()
        && key.len() > root.len()
        && key.starts_with(&root)
        && key.as_bytes().get(root.len()) == Some(&b'/')
}

fn mtime_ms(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()?;
    let millis = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    i64::try_from(millis).ok()
}

struct Discovery {
    include_external: bool,
    files: Vec<MemoryFileInfo>,
    processed: HashSet<String>,
}

impl Discovery {
    fn external_allowed(&self, is_user: bool) -> bool {
        // AR-GLOB-01: User-layer external includes are always allowed.
        // AR-GLOB-03: other layers require the request directory's approval,
        // which defaults to false (fail-closed) when it cannot be read.
        is_user || self.include_external
    }

    fn add_file(
        &mut self,
        path: &Path,
        memory_type: MemoryType,
        parent: Option<String>,
        external_allowed: bool,
    ) {
        if !path.is_file() {
            return;
        }
        let key = path_key(path);
        if !self.processed.insert(key) {
            return;
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        let Ok(frontmatter) = parse_frontmatter(&raw) else {
            return;
        };
        let content = processed_content(&raw);
        self.files.push(MemoryFileInfo {
            path: path.to_string_lossy().into_owned(),
            r#type: memory_type,
            content,
            parent,
            globs: frontmatter.globs,
            content_differs_from_disk: None,
            raw_content: None,
            mtime_ms: mtime_ms(path),
            recall_count: None,
        });
        self.add_includes(path, &raw, memory_type, external_allowed);
    }

    fn add_includes(
        &mut self,
        source: &Path,
        raw: &str,
        memory_type: MemoryType,
        external_allowed: bool,
    ) {
        let Some(parent) = source.parent() else {
            return;
        };
        let source_key = source.to_string_lossy().into_owned();
        let mut targets = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(target) = trimmed.strip_prefix("@include external ") {
                if external_allowed {
                    targets.push(target.trim().to_owned());
                }
            } else if let Some(target) = trimmed.strip_prefix("@include ") {
                let target = target.trim();
                if !target.is_empty() && !target.starts_with("external ") {
                    targets.push(target.to_owned());
                }
            }
        }
        for target in targets {
            let raw_target = Path::new(&target);
            let resolved = if raw_target.is_absolute() {
                normalize_path(raw_target)
            } else {
                normalize_path(&parent.join(raw_target))
            };
            self.add_file(&resolved, memory_type, Some(source_key.clone()), false);
        }
    }

    fn scan_layer(&mut self, directory: &Path, memory_type: MemoryType, is_user: bool) {
        if !directory.is_dir() {
            return;
        }
        let external_allowed = self.external_allowed(is_user);
        for candidate in layer_instruction_files(directory) {
            self.add_file(&candidate, memory_type, None, external_allowed);
        }
        for rules in layer_rule_dirs(directory) {
            self.scan_rules(&rules, memory_type, external_allowed);
        }
    }

    fn scan_compat_user(&mut self, home: &Path) {
        let compat = home.join(".claude");
        if !compat.is_dir() {
            return;
        }
        let external_allowed = self.external_allowed(true);
        for candidate in compat_instruction_files(&compat) {
            self.add_file(&candidate, MemoryType::User, None, external_allowed);
        }
        self.scan_rules(
            &compat_rule_dir(&compat),
            MemoryType::User,
            external_allowed,
        );
    }

    fn scan_rules(&mut self, directory: &Path, memory_type: MemoryType, external_allowed: bool) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            })
            .collect();
        paths.sort();
        for path in paths {
            self.add_file(&path, memory_type, None, external_allowed);
        }
    }
}

pub(crate) fn discover_global_files(config: &MemoryGlobalConfig) -> Vec<MemoryFileInfo> {
    discover_global_files_with_approval(config, None)
}

pub(crate) fn discover_global_files_with_approval(
    config: &MemoryGlobalConfig,
    include_external: Option<bool>,
) -> Vec<MemoryFileInfo> {
    let mut discovery = Discovery {
        include_external: include_external.unwrap_or(config.include_external),
        files: Vec::new(),
        processed: HashSet::new(),
    };
    discovery.scan_layer(&config.managed_dir(), MemoryType::Managed, false);
    if config.user_settings_enabled {
        discovery.scan_layer(&config.user_dir(), MemoryType::User, true);
        discovery.scan_compat_user(&config.home_dir());
    }
    discovery.files
}
