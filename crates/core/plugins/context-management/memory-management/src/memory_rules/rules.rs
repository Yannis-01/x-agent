//! Rule memory service implementation.

use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

use context_management_contracts::memory::{
    IoError, MemoryError, MemoryFileInfo, MemoryLayer, MemoryRulesApi, MemoryType,
};
use tracing::warn;

use crate::memory_rules::{
    config::MemoryRulesConfig,
    frontmatter::{parse_frontmatter, processed_content},
    glob::match_glob,
};

/// Rule memory service.
#[derive(Debug, Clone)]
pub struct MemoryRules {
    config: MemoryRulesConfig,
    warned_parse_failures: Arc<Mutex<HashSet<PathBuf>>>,
}

impl MemoryRules {
    /// Create a service with configuration.
    pub fn new(config: MemoryRulesConfig) -> Self {
        Self {
            config,
            warned_parse_failures: Arc::default(),
        }
    }

    /// Current configuration.
    pub fn config(&self) -> &MemoryRulesConfig {
        &self.config
    }

    /// List rule files in project `.cac/rules` and user `~/.cac/rules`.
    pub fn list_rule_memories(&self, directory: &str) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        let mut files = Vec::new();
        for (rule_dir, memory_type) in self.rule_dirs(directory) {
            scan_rule_dir(self, &rule_dir, memory_type, &mut files);
        }
        Ok(files)
    }

    /// Read one rule file.
    pub fn get_rule_memory(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        if filename.trim().is_empty() {
            return Err(MemoryError::PathForbidden("empty rule filename".into()));
        }
        let raw = Path::new(filename);
        let dirs = self.rule_dirs(directory);
        if raw.is_absolute() {
            let normalized = normalize_path(raw);
            for (rule_dir, memory_type) in &dirs {
                if within(&normalized, rule_dir) {
                    return read_rule_file(&normalized, *memory_type);
                }
            }
            return Err(MemoryError::PathForbidden(
                "rule path escapes rule directories".into(),
            ));
        }
        if raw
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::RootDir))
        {
            return Err(MemoryError::PathForbidden(
                "rule filename must be relative".into(),
            ));
        }
        for (rule_dir, memory_type) in &dirs {
            let candidate = normalize_path(&rule_dir.join(raw));
            if !within(&candidate, rule_dir) && candidate != *rule_dir {
                continue;
            }
            if candidate.is_file() {
                return read_rule_file(&candidate, *memory_type);
            }
        }
        Err(MemoryError::Io(IoError {
            kind: "notfound".into(),
            message: "rule memory file not found".into(),
        }))
    }

    /// Match conditional rules whose globs hit any context path.
    pub fn match_conditional_rules(
        &self,
        directory: &str,
        context_paths: &[String],
    ) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        let mut matches = Vec::new();
        let base = self.project_root(directory);
        for file in self.list_rule_memories(directory)? {
            let Ok(raw) = fs::read_to_string(&file.path) else {
                continue;
            };
            let Ok(frontmatter) = parse_frontmatter(&raw) else {
                self.warn_parse_failure_once(Path::new(&file.path));
                continue;
            };
            if frontmatter.effective_layer() == MemoryLayer::Persistent {
                continue;
            }
            let Some(globs) = frontmatter.globs else {
                continue;
            };
            let candidates = context_candidates(context_paths, &base, directory);
            if globs
                .iter()
                .any(|glob| candidates.iter().any(|path| match_glob(glob, path)))
            {
                matches.push(file);
            }
        }
        Ok(matches)
    }

    /// Resolve effective layer for a rule file.
    pub fn effective_rule_layer(&self, directory: &str, filename: &str) -> Option<MemoryLayer> {
        let raw = Path::new(filename);
        let path = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.get_rule_memory(directory, filename).ok()?.path.into()
        };
        let content = fs::read_to_string(path).ok()?;
        let frontmatter = parse_frontmatter(&content).ok()?;
        Some(frontmatter.effective_layer())
    }

    fn project_config_dir(&self, directory: &str) -> PathBuf {
        let start = absolute_directory(Path::new(directory));
        if start.file_name().and_then(|name| name.to_str()) == Some(".cac") {
            return start;
        }
        for ancestor in start.ancestors() {
            let candidate = ancestor.join(".cac");
            if candidate.is_dir() {
                return candidate;
            }
        }
        start.join(".cac")
    }

    fn project_root(&self, directory: &str) -> PathBuf {
        let config_dir = self.project_config_dir(directory);
        config_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| absolute_directory(Path::new(directory)))
    }

    fn rule_dirs(&self, directory: &str) -> Vec<(PathBuf, MemoryType)> {
        let mut dirs = vec![(
            normalize_path(&self.project_config_dir(directory).join("rules")),
            MemoryType::Project,
        )];
        if self.config.user_settings_enabled {
            dirs.push((
                normalize_path(&self.config.user_dir().join("rules")),
                MemoryType::User,
            ));
        }
        dirs
    }

    fn warn_parse_failure_once(&self, path: &Path) {
        let inserted = {
            let mut warned = self
                .warned_parse_failures
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            warned.insert(path.to_path_buf())
        };
        if inserted {
            let rule = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            agent_telemetry::event!(Warn, "memory_rule_frontmatter_parse_failed");
            warn!(rule = %rule, "memory_rule_frontmatter_parse_failed");
        }
    }
}

impl MemoryRulesApi for MemoryRules {
    fn list_rule_memories(&self, directory: &str) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        self.list_rule_memories(directory)
    }

    fn get_rule_memory(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        self.get_rule_memory(directory, filename)
    }

    fn match_conditional_rules(
        &self,
        directory: &str,
        context_paths: &[String],
    ) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        self.match_conditional_rules(directory, context_paths)
    }

    fn effective_rule_layer(&self, directory: &str, filename: &str) -> Option<MemoryLayer> {
        self.effective_rule_layer(directory, filename)
    }
}

fn scan_rule_dir(
    rules: &MemoryRules,
    directory: &Path,
    memory_type: MemoryType,
    files: &mut Vec<MemoryFileInfo>,
) {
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
        if files.iter().any(|file| file.path == path.to_string_lossy()) {
            continue;
        }
        match read_rule_file(&path, memory_type) {
            Ok(file) => files.push(file),
            Err(MemoryError::Internal(_)) => rules.warn_parse_failure_once(&path),
            Err(_) => {}
        }
    }
}

fn read_rule_file(path: &Path, memory_type: MemoryType) -> Result<MemoryFileInfo, MemoryError> {
    let raw = fs::read_to_string(path)?;
    let frontmatter = parse_frontmatter(&raw).map_err(MemoryError::Internal)?;
    let mtime_ms = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| {
            let millis = modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis();
            i64::try_from(millis).ok()
        });
    Ok(MemoryFileInfo {
        path: path.to_string_lossy().into_owned(),
        r#type: memory_type,
        content: processed_content(&raw),
        parent: None,
        globs: frontmatter.globs,
        content_differs_from_disk: None,
        raw_content: None,
        mtime_ms,
        recall_count: None,
    })
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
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

fn absolute_directory(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    normalize_path(&absolute)
}

fn key(path: &Path) -> String {
    let mut text = normalize_path(path).to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix("//?/UNC/") {
            text = format!("//{rest}");
        } else if let Some(rest) = text.strip_prefix("//?/") {
            text = rest.to_owned();
        }
    }
    let trimmed = text.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

fn within(path: &Path, directory: &Path) -> bool {
    let path_key = key(path);
    let dir_key = key(directory);
    !dir_key.is_empty()
        && path_key.len() > dir_key.len()
        && path_key.starts_with(&dir_key)
        && path_key.as_bytes().get(dir_key.len()) == Some(&b'/')
}

fn context_candidates(context_paths: &[String], base: &Path, directory: &str) -> Vec<String> {
    let root_key = key(base);
    let mut candidates = Vec::new();
    for raw in context_paths {
        if raw.trim().is_empty() {
            continue;
        }
        let raw_path = Path::new(raw);
        let normalized = if raw_path.is_absolute() {
            normalize_path(raw_path)
        } else {
            normalize_path(&absolute_directory(Path::new(directory)).join(raw_path))
        };
        let key_text = key(&normalized);
        if key_text.starts_with(&root_key) && key_text.as_bytes().get(root_key.len()) == Some(&b'/')
        {
            candidates.push(key_text[root_key.len() + 1_usize..].to_owned());
        }
        let raw_normalized = raw.replace('\\', "/");
        let trimmed = raw_normalized
            .strip_prefix("./")
            .unwrap_or(&raw_normalized)
            .trim_matches('/')
            .to_owned();
        if cfg!(windows) {
            candidates.push(trimmed.to_ascii_lowercase());
        } else {
            candidates.push(trimmed);
        }
    }
    candidates
}
