//! Skill registry plus the bundled filesystem provider.
//!
//! The split mirrors the reference harness design: a provider only discovers
//! and loads candidates, while the registry owns merge order, visibility and
//! prompt rendering. Other plugins can contribute sources through
//! [`SkillCatalog::register_provider`] / [`skill_command_contracts::SkillCatalogService::register_provider`].

use codeagent_extension_assets::{
    AssetError, DEFAULT_MAX_FILE_BYTES, display_path, read_frontmatter_file, validate_skill_name,
};
use serde::{Deserialize, Serialize};
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillDefinition, SkillProvider, SkillSummary,
};
use skill_command_contracts::{ExtensionProviderId, SkillCatalogBackend};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// Configuration handed to the plugin by the composition root.
#[derive(Clone, Debug)]
pub struct SkillConfig {
    pub user_root: PathBuf,
    pub project_root: PathBuf,
    /// Optional JSON state file for enabled/disabled skills.
    pub state_path: Option<PathBuf>,
    pub max_file_bytes: usize,
}

impl SkillConfig {
    /// Default roots for a local server: user-level `~/.cac/skills` and a
    /// project-level `.cac/skills` below the process working directory.
    pub fn for_data_dir(data_dir: &Path) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            user_root: home_dir().join(".cac").join("skills"),
            project_root: cwd.join(".cac").join("skills"),
            state_path: Some(data_dir.join("extensions").join("skills.json")),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    pub fn new(user_root: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            user_root: user_root.into(),
            project_root: project_root.into(),
            state_path: None,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The bundled directory provider for one scope. It rescans on every query so
/// file changes are visible without a reload; the catalog is small enough that
/// this is cheap. It deliberately has no visibility state: only the registry
/// decides whether a skill is enabled or disabled.
///
/// Mount one provider per scope (`User`, `Project`); the registry resolves
/// collisions by scope, so this provider never needs to know about the others.
pub struct FileSystemSkillProvider {
    root: PathBuf,
    scope: ExtensionScope,
    max_file_bytes: usize,
}

#[derive(Clone, Debug)]
struct LoadedSkill {
    name: String,
    description: String,
    when_to_use: Option<String>,
    version: Option<String>,
    scope: ExtensionScope,
    path: String,
    content: String,
}

impl FileSystemSkillProvider {
    pub fn new(root: impl Into<PathBuf>, scope: ExtensionScope, max_file_bytes: usize) -> Self {
        Self {
            root: root.into(),
            scope,
            max_file_bytes,
        }
    }

    /// Convenience: a user-scope provider with the default file size limit.
    pub fn user(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::User, DEFAULT_MAX_FILE_BYTES)
    }

    /// Convenience: a project-scope provider with the default file size limit.
    pub fn project(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::Project, DEFAULT_MAX_FILE_BYTES)
    }

    fn scan(&self) -> Vec<LoadedSkill> {
        scan_root(&self.root, self.scope, self.max_file_bytes)
    }

    fn summary(skill: &LoadedSkill) -> SkillSummary {
        SkillSummary {
            name: skill.name.clone(),
            description: skill.description.clone(),
            when_to_use: skill.when_to_use.clone(),
            version: skill.version.clone(),
            scope: skill.scope,
            // Visibility is registry state; the provider always reports the
            // candidate as visible and the registry overrides this field.
            enabled: true,
            path: skill.path.clone(),
        }
    }
}

impl SkillProvider for FileSystemSkillProvider {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(self.scan().iter().map(Self::summary).collect())
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        let skill = self
            .scan()
            .into_iter()
            .find(|skill| skill.name == name)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))?;
        Ok(SkillDefinition {
            summary: Self::summary(&skill),
            content: skill.content,
        })
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
    }
}

struct RegisteredSkillProvider {
    id: ExtensionProviderId,
    provider: std::sync::Arc<dyn SkillProvider>,
    scope: ExtensionScope,
    priority: u32,
}

/// Merge, visibility and rendering owner. Name collisions resolve by scope
/// (`Project` beats `User`), then by the provider's `priority()`, then by
/// registration order. The provider list is kept sorted by that key so the
/// first provider that knows a name is the winner.
pub struct SkillCatalog {
    providers: Mutex<Vec<RegisteredSkillProvider>>,
    disabled: Mutex<BTreeSet<String>>,
    state_path: Option<PathBuf>,
    next_provider_id: AtomicU64,
}

impl SkillCatalog {
    pub fn new(state_path: Option<PathBuf>) -> Self {
        Self {
            providers: Mutex::new(Vec::new()),
            disabled: Mutex::new(read_disabled(state_path.as_deref())),
            state_path,
            next_provider_id: AtomicU64::new(1),
        }
    }

    /// Convenience constructor: one filesystem provider per scope.
    pub fn load(config: &SkillConfig) -> Result<Self, ExtensionError> {
        let catalog = Self::new(config.state_path.clone());
        catalog.register_provider(std::sync::Arc::new(FileSystemSkillProvider::new(
            &config.user_root,
            ExtensionScope::User,
            config.max_file_bytes,
        )));
        catalog.register_provider(std::sync::Arc::new(FileSystemSkillProvider::new(
            &config.project_root,
            ExtensionScope::Project,
            config.max_file_bytes,
        )));
        Ok(catalog)
    }

    pub fn register_provider(
        &self,
        provider: std::sync::Arc<dyn SkillProvider>,
    ) -> ExtensionProviderId {
        let id = self.next_provider_id.fetch_add(1, Ordering::Relaxed);
        let scope = provider.scope();
        let priority = provider.priority();
        if let Ok(mut providers) = self.providers.lock() {
            // Higher scope first, then higher priority, then earlier id. Using
            // a stable insertion keeps registration order as the final tie-break.
            let index = providers
                .iter()
                .position(|entry| (entry.scope, entry.priority) < (scope, priority))
                .unwrap_or(providers.len());
            providers.insert(
                index,
                RegisteredSkillProvider {
                    id,
                    provider,
                    scope,
                    priority,
                },
            );
        }
        id
    }

    pub fn unregister_provider(&self, id: ExtensionProviderId) {
        if let Ok(mut providers) = self.providers.lock() {
            providers.retain(|entry| entry.id != id);
        }
    }

    fn snapshot(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        let providers = self
            .providers
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill provider lock is poisoned".into()))?;
        let mut merged = BTreeMap::new();
        for entry in providers.iter() {
            match entry.provider.list() {
                Ok(skills) => {
                    for skill in skills {
                        // Providers are ordered best-first; the first claim wins.
                        merged.entry(skill.name.clone()).or_insert(skill);
                    }
                }
                Err(error) => {
                    tracing::warn!(provider_id = entry.id, error = %error, "skill provider skipped");
                }
            }
        }
        let disabled = self
            .disabled
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        let mut skills: Vec<_> = merged
            .into_values()
            .map(|mut skill| {
                skill.enabled = !disabled.contains(&skill.name);
                skill
            })
            .collect();
        skills.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(skills)
    }

    fn definition(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        let providers = self
            .providers
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill provider lock is poisoned".into()))?;
        for entry in providers.iter() {
            match entry.provider.get(name) {
                Ok(mut definition) => {
                    definition.summary.enabled = self.enabled(name)?;
                    return Ok(definition);
                }
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }

    fn enabled(&self, name: &str) -> Result<bool, ExtensionError> {
        let disabled = self
            .disabled
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        Ok(!disabled.contains(name))
    }
}

impl SkillCatalogBackend for SkillCatalog {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.snapshot()
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.definition(name)
    }

    fn load(&self, name: &str) -> Result<String, ExtensionError> {
        if !self.enabled(name)? {
            return Err(ExtensionError::Disabled(name.to_owned()));
        }
        Ok(self.definition(name)?.content)
    }

    fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError> {
        // Ensure the name is currently resolvable before persisting a toggle.
        let _ = self.definition(name)?;
        let mut disabled = self
            .disabled
            .lock()
            .map_err(|_| ExtensionError::Unavailable("skill state lock is poisoned".into()))?;
        let previous = disabled.clone();
        if enabled {
            disabled.remove(name);
        } else {
            disabled.insert(name.to_owned());
        }
        if let Err(error) = write_disabled(self.state_path.as_deref(), &disabled) {
            *disabled = previous;
            return Err(error);
        }
        drop(disabled);
        Ok(self.get(name)?.summary)
    }

    fn register_provider(
        &self,
        provider: std::sync::Arc<dyn SkillProvider>,
    ) -> ExtensionProviderId {
        SkillCatalog::register_provider(self, provider)
    }

    fn unregister_provider(&self, id: ExtensionProviderId) {
        SkillCatalog::unregister_provider(self, id);
    }
}

fn scan_root(root: &Path, scope: ExtensionScope, max_file_bytes: usize) -> Vec<LoadedSkill> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    let mut skills = Vec::new();
    for path in paths {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::warn!(path = %display_path(&path), error = %error, "skill entry skipped");
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        let (file, directory) = if metadata.is_dir() {
            let file = path.join("SKILL.md");
            if !file.is_file() {
                continue;
            }
            (file, path.clone())
        } else if metadata.is_file() && path.extension().is_some_and(|extension| extension == "md")
        {
            (path.clone(), root.to_path_buf())
        } else {
            continue;
        };
        match load_skill(&file, &directory, scope, max_file_bytes) {
            Ok(skill) => skills.push(skill),
            Err(error) => {
                tracing::warn!(path = %display_path(&file), reason = error.reason(), "skill skipped");
            }
        }
    }
    skills
}

fn load_skill(
    file: &Path,
    directory: &Path,
    scope: ExtensionScope,
    max_file_bytes: usize,
) -> Result<LoadedSkill, AssetError> {
    let frontmatter = read_frontmatter_file(file, max_file_bytes)?;
    let fallback_name = directory
        .file_name()
        .or_else(|| file.file_stem())
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let name = frontmatter
        .text("name")
        .unwrap_or(fallback_name)
        .trim()
        .to_owned();
    validate_skill_name(&name)?;
    let content = frontmatter.body.trim().to_owned();
    if content.is_empty() {
        return Err(AssetError::MissingFrontmatter);
    }
    let description = frontmatter
        .text("description")
        .map(str::to_owned)
        .unwrap_or_else(|| first_line(&content))
        .chars()
        .take(500)
        .collect();
    Ok(LoadedSkill {
        name,
        description,
        when_to_use: frontmatter
            .text("when_to_use")
            .or_else(|| frontmatter.text("when-to-use"))
            .map(str::to_owned),
        version: frontmatter.scalar("version"),
        scope,
        path: display_path(file),
        content,
    })
}

fn first_line(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_owned())
        .unwrap_or_default()
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    version: u8,
    #[serde(default)]
    disabled: Vec<String>,
}

fn read_disabled(path: Option<&Path>) -> BTreeSet<String> {
    let Some(path) = path else {
        return BTreeSet::new();
    };
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeSet::new(),
        Err(error) => {
            tracing::warn!(path = %display_path(path), error = %error, "skill state unreadable");
            return BTreeSet::new();
        }
    };
    match serde_json::from_str::<StateFile>(&raw) {
        Ok(state) if state.version == 1 => state
            .disabled
            .into_iter()
            .filter(|name| validate_skill_name(name).is_ok())
            .collect(),
        Ok(_) => BTreeSet::new(),
        Err(error) => {
            tracing::warn!(path = %display_path(path), error = %error, "skill state ignored");
            BTreeSet::new()
        }
    }
}

fn write_disabled(path: Option<&Path>, disabled: &BTreeSet<String>) -> Result<(), ExtensionError> {
    let Some(path) = path else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    }
    let state = StateFile {
        version: 1,
        disabled: disabled.iter().cloned().collect(),
    };
    let encoded = serde_json::to_vec(&state)
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, encoded)
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    // Windows cannot atomically replace an existing file with rename; a
    // short remove+rename window is acceptable for this single-user state.
    let _ = fs::remove_file(path);
    fs::rename(&temporary, path).map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}
