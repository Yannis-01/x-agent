//! Command registry plus the bundled filesystem provider.
//!
//! Providers own discovery; the registry owns merge order and rendering.
//! Other plugins can contribute sources through
//! [`CommandCatalog::register_provider`] / [`skill_command_contracts::CommandCatalogService::register_provider`].

use codeagent_extension_assets::{
    AssetError, DEFAULT_MAX_FILE_BYTES, display_path, read_frontmatter_file, validate_command_name,
};
use skill_command_contracts::{CommandCatalogBackend, ExtensionProviderId};
use skill_command_contracts::{
    CommandDefinition, CommandProvider, CommandSummary, ExtensionError, ExtensionScope,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Debug)]
pub struct CommandConfig {
    pub user_root: PathBuf,
    pub project_root: PathBuf,
    pub max_file_bytes: usize,
}

impl CommandConfig {
    pub fn for_cwd(cwd: &Path) -> Self {
        Self {
            user_root: home_dir().join(".cac").join("commands"),
            project_root: cwd.join(".cac").join("commands"),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    pub fn new(user_root: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            user_root: user_root.into(),
            project_root: project_root.into(),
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

#[derive(Clone, Debug)]
struct LoadedCommand {
    name: String,
    description: String,
    scope: ExtensionScope,
    path: String,
    content: String,
}

/// The bundled directory provider for one scope. It rescans on every query so
/// file changes are visible without a reload; the catalogue is small enough
/// that this is cheap. Mount one provider per scope; the registry resolves
/// collisions, so this provider never needs to know about the others.
pub struct FileSystemCommandProvider {
    root: PathBuf,
    scope: ExtensionScope,
    max_file_bytes: usize,
}

impl FileSystemCommandProvider {
    pub fn new(root: impl Into<PathBuf>, scope: ExtensionScope, max_file_bytes: usize) -> Self {
        Self {
            root: root.into(),
            scope,
            max_file_bytes,
        }
    }

    pub fn user(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::User, DEFAULT_MAX_FILE_BYTES)
    }

    pub fn project(root: impl Into<PathBuf>) -> Self {
        Self::new(root, ExtensionScope::Project, DEFAULT_MAX_FILE_BYTES)
    }

    fn scan(&self) -> Vec<LoadedCommand> {
        scan_root(&self.root, self.scope, self.max_file_bytes)
    }

    fn summary(command: &LoadedCommand) -> CommandSummary {
        CommandSummary {
            name: command.name.clone(),
            description: command.description.clone(),
            scope: command.scope,
            path: command.path.clone(),
        }
    }
}

impl CommandProvider for FileSystemCommandProvider {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(self.scan().iter().map(Self::summary).collect())
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        let command = self
            .scan()
            .into_iter()
            .find(|command| command.name == name)
            .ok_or_else(|| ExtensionError::NotFound(name.to_owned()))?;
        Ok(CommandDefinition {
            summary: Self::summary(&command),
            content: command.content,
        })
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
    }
}

struct RegisteredCommandProvider {
    id: ExtensionProviderId,
    provider: std::sync::Arc<dyn CommandProvider>,
    scope: ExtensionScope,
    priority: u32,
}

/// Merge owner. Name collisions resolve by scope (`Project` beats `User`),
/// then by the provider's `priority()`, then by registration order.
pub struct CommandCatalog {
    providers: Mutex<Vec<RegisteredCommandProvider>>,
    next_provider_id: AtomicU64,
}

impl CommandCatalog {
    pub fn new() -> Self {
        Self {
            providers: Mutex::new(Vec::new()),
            next_provider_id: AtomicU64::new(1),
        }
    }

    /// Convenience constructor: one filesystem provider per scope.
    pub fn load(config: &CommandConfig) -> Result<Self, ExtensionError> {
        let catalog = Self::new();
        catalog.register_provider(std::sync::Arc::new(FileSystemCommandProvider::new(
            &config.user_root,
            ExtensionScope::User,
            config.max_file_bytes,
        )));
        catalog.register_provider(std::sync::Arc::new(FileSystemCommandProvider::new(
            &config.project_root,
            ExtensionScope::Project,
            config.max_file_bytes,
        )));
        Ok(catalog)
    }

    pub fn register_provider(
        &self,
        provider: std::sync::Arc<dyn CommandProvider>,
    ) -> ExtensionProviderId {
        let id = self.next_provider_id.fetch_add(1, Ordering::Relaxed);
        let scope = provider.scope();
        let priority = provider.priority();
        if let Ok(mut providers) = self.providers.lock() {
            // Higher scope first, then higher priority, then earlier id.
            let index = providers
                .iter()
                .position(|entry| (entry.scope, entry.priority) < (scope, priority))
                .unwrap_or(providers.len());
            providers.insert(
                index,
                RegisteredCommandProvider {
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

    fn snapshot(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        let providers = self
            .providers
            .lock()
            .map_err(|_| ExtensionError::Unavailable("command provider lock is poisoned".into()))?;
        let mut merged = BTreeMap::new();
        for entry in providers.iter() {
            match entry.provider.list() {
                Ok(commands) => {
                    for command in commands {
                        merged.entry(command.name.clone()).or_insert(command);
                    }
                }
                Err(error) => {
                    tracing::warn!(provider_id = entry.id, error = %error, "command provider skipped");
                }
            }
        }
        let mut commands: Vec<_> = merged.into_values().collect();
        commands.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(commands)
    }

    fn definition(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        let providers = self
            .providers
            .lock()
            .map_err(|_| ExtensionError::Unavailable("command provider lock is poisoned".into()))?;
        for entry in providers.iter() {
            match entry.provider.get(name) {
                Ok(definition) => return Ok(definition),
                Err(ExtensionError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }
}

impl Default for CommandCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandCatalogBackend for CommandCatalog {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        self.snapshot()
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.definition(name)
    }

    fn load(&self, name: &str) -> Result<String, ExtensionError> {
        Ok(self.definition(name)?.content)
    }

    fn register_provider(
        &self,
        provider: std::sync::Arc<dyn CommandProvider>,
    ) -> ExtensionProviderId {
        CommandCatalog::register_provider(self, provider)
    }

    fn unregister_provider(&self, id: ExtensionProviderId) {
        CommandCatalog::unregister_provider(self, id);
    }
}

fn scan_root(root: &Path, scope: ExtensionScope, max_file_bytes: usize) -> Vec<LoadedCommand> {
    let mut commands = Vec::new();
    walk(root, root, scope, max_file_bytes, 0, &mut commands);
    commands
}

fn walk(
    root: &Path,
    directory: &Path,
    scope: ExtensionScope,
    max_file_bytes: usize,
    depth: usize,
    commands: &mut Vec<LoadedCommand>,
) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::warn!(path = %display_path(&path), error = %error, "command entry skipped");
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            walk(root, &path, scope, max_file_bytes, depth + 1, commands);
            continue;
        }
        if !metadata.is_file() || !path.extension().is_some_and(|extension| extension == "md") {
            continue;
        }
        let Some(name) = command_name(root, &path) else {
            continue;
        };
        if validate_command_name(&name).is_err() {
            continue;
        }
        match load_command(&path, &name, scope, max_file_bytes) {
            Ok(command) => commands.push(command),
            Err(error) => {
                tracing::warn!(path = %display_path(&path), reason = error.reason(), "command skipped");
            }
        }
    }
}

fn command_name(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return None;
        };
        let text = part.to_str()?.trim();
        if text.is_empty() || text == "." || text == ".." {
            return None;
        }
        parts.push(text.to_owned());
    }
    let last = parts.pop()?;
    let stem = last.strip_suffix(".md").unwrap_or(&last);
    if stem.is_empty() {
        return None;
    }
    parts.push(stem.to_owned());
    Some(parts.join(":"))
}

fn load_command(
    path: &Path,
    name: &str,
    scope: ExtensionScope,
    max_file_bytes: usize,
) -> Result<LoadedCommand, AssetError> {
    let frontmatter = read_frontmatter_file(path, max_file_bytes)?;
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
    Ok(LoadedCommand {
        name: name.to_owned(),
        description,
        scope,
        path: display_path(path),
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
