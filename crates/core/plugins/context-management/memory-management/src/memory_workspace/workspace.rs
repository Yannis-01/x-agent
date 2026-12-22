//! Workspace memory service implementation.

use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::memory::{
    MemoryDeletePayload, MemoryError, MemoryFileInfo, MemoryFilesResult, MemoryIndexService,
    MemoryRulesService, MemoryScanResult, MemoryStats, MemoryStatsService, MemoryToolDecision,
    MemoryType, MemoryWorkspaceApi, ScanOptions,
};
use tracing::{debug, warn};

use crate::memory_workspace::{
    config::{DirectorySettingsSnapshot, MemoryWorkspaceConfig, absolute_directory},
    detect::{
        is_deletable_memory_path, is_memory_file as detect_memory_file, is_within_directory,
        normalize_path, path_key,
    },
    discover::discover_with_stats,
    frontmatter::{parse_frontmatter, processed_content},
    gate::can_use_tool,
    recall::{MemoryEventEmitter, NoopMemoryEventEmitter, RecallState},
    scan::{build_memory_prompt, mtime_ms, scan_memory_files_with_status, validate_memory_index},
};

const MAX_FILE_LIMIT: u32 = 500;

/// Workspace memory service. Clones share prefetch and surfacing state.
#[derive(Clone)]
pub struct MemoryWorkspace {
    pub(crate) config: MemoryWorkspaceConfig,
    pub(crate) index: Option<Arc<MemoryIndexService>>,
    pub(crate) stats: Option<Arc<MemoryStatsService>>,
    pub(crate) events: Arc<dyn MemoryEventEmitter>,
    pub(crate) recall: Arc<RecallState>,
    pub(crate) rules: Option<Arc<MemoryRulesService>>,
    pub(crate) directory_settings: Arc<Mutex<HashMap<String, DirectorySettingsSnapshot>>>,
}

impl MemoryWorkspace {
    /// Create a workspace service without index/statistics adapters.
    pub fn new(config: MemoryWorkspaceConfig) -> Self {
        Self {
            config,
            index: None,
            stats: None,
            events: Arc::new(NoopMemoryEventEmitter),
            recall: Arc::new(RecallState::default()),
            rules: None,
            directory_settings: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Attach index and statistics services.
    pub fn with_services(
        mut self,
        index: Arc<MemoryIndexService>,
        stats: Arc<MemoryStatsService>,
    ) -> Self {
        self.index = Some(index);
        self.stats = Some(stats);
        self
    }

    /// Attach only a statistics service.
    pub fn with_stats_service(mut self, stats: Arc<MemoryStatsService>) -> Self {
        self.stats = Some(stats);
        self
    }

    /// Attach an event emitter.
    pub fn with_event_emitter(mut self, emitter: Arc<dyn MemoryEventEmitter>) -> Self {
        self.events = emitter;
        self
    }

    /// Attach the optional rule memory service used for conditional injection.
    pub fn with_rules_service(mut self, rules: Arc<MemoryRulesService>) -> Self {
        self.rules = Some(rules);
        self
    }

    /// Current configuration.
    pub fn config(&self) -> &MemoryWorkspaceConfig {
        &self.config
    }

    fn base_directory_settings(&self) -> DirectorySettingsSnapshot {
        DirectorySettingsSnapshot {
            settings: self.config.settings.clone(),
            additional_directories: self.config.additional_directories.clone(),
        }
    }

    fn directory_settings_key(directory: &str) -> String {
        path_key(&absolute_directory(Path::new(directory)))
    }

    /// Snapshot cached for a directory, falling back to the base configuration.
    pub fn directory_settings_snapshot(&self, directory: &str) -> DirectorySettingsSnapshot {
        let key = Self::directory_settings_key(directory);
        self.directory_settings
            .lock()
            .ok()
            .and_then(|cache| cache.get(&key).cloned())
            .unwrap_or_else(|| self.base_directory_settings())
    }

    /// Drop the cached settings for one directory.
    pub fn invalidate_directory_settings(&self, directory: &str) {
        let key = Self::directory_settings_key(directory);
        if let Ok(mut cache) = self.directory_settings.lock() {
            cache.remove(&key);
        }
    }

    /// Drop all per-directory settings snapshots.
    pub fn clear_directory_settings_cache(&self) {
        if let Ok(mut cache) = self.directory_settings.lock() {
            cache.clear();
        }
    }

    /// Resolve and cache merged settings for one request directory.
    ///
    /// Each async request boundary (HTTP handler or prefetch listener start)
    /// refreshes this directory's entry so different sessions/directories never
    /// share a process-level settings snapshot.
    pub async fn resolve_directory_settings(
        &self,
        provider: Option<&SettingsProvider>,
        directory: &str,
    ) -> DirectorySettingsSnapshot {
        let directory_path = absolute_directory(Path::new(directory));
        let mut snapshot = match provider {
            Some(provider) => {
                let directory_text = directory_path.to_string_lossy();
                let root = self.config.project_root(&directory_text);
                let (settings, additional_directories) =
                    crate::memory_workspace::settings::read_workspace(
                        provider,
                        &root,
                        &directory_path,
                    )
                    .await;
                DirectorySettingsSnapshot {
                    settings,
                    additional_directories,
                }
            }
            None => self.base_directory_settings(),
        };
        let approved = match provider {
            Some(provider) => {
                crate::memory_workspace::settings::read_include_external(provider, &directory_path)
                    .await
            }
            None => None,
        };
        snapshot.settings.include_external = approved.unwrap_or(self.config.include_external);
        snapshot.settings.memory_layer_filter = self.config.settings.memory_layer_filter;
        snapshot.settings.include_conditional = self.config.settings.include_conditional;
        if let Ok(mut cache) = self.directory_settings.lock() {
            cache.insert(Self::directory_settings_key(directory), snapshot.clone());
        }
        snapshot
    }

    /// Resolve and cache settings from a required provider.
    pub async fn refresh_directory_settings(
        &self,
        provider: &SettingsProvider,
        directory: &str,
    ) -> DirectorySettingsSnapshot {
        self.resolve_directory_settings(Some(provider), directory)
            .await
    }

    pub(crate) fn effective_config_for_directory(&self, directory: &str) -> MemoryWorkspaceConfig {
        self.config
            .with_snapshot(&self.directory_settings_snapshot(directory))
    }

    fn with_config(&self, config: MemoryWorkspaceConfig) -> Self {
        Self {
            config,
            index: self.index.clone(),
            stats: self.stats.clone(),
            events: self.events.clone(),
            recall: self.recall.clone(),
            rules: self.rules.clone(),
            directory_settings: self.directory_settings.clone(),
        }
    }

    fn read_stats_map(&self, directory: &Path) -> MemoryStats {
        self.stats
            .as_ref()
            .and_then(|stats| stats.read_memory_stats(&directory.to_string_lossy()).ok())
            .unwrap_or_default()
    }

    fn classify_path(&self, directory: &str, path: &Path) -> MemoryType {
        let key = path_key(path);
        let lower = key.to_ascii_lowercase();
        if is_within_directory(path, &self.config.auto_memory_dir(directory)) {
            return MemoryType::AutoMem;
        }
        if lower.contains("/agent-memory") {
            return MemoryType::AgentMemory;
        }
        if lower.ends_with("/agents.local.md") || lower.ends_with("/claude.local.md") {
            return MemoryType::Local;
        }
        if lower.contains("/.cac/rules/")
            || lower.contains("/.claude/rules/")
            || lower.ends_with("/agents.md")
            || lower.ends_with("/claude.md")
        {
            return MemoryType::Project;
        }
        MemoryType::AutoMem
    }

    fn file_info(&self, directory: &str, path: &Path) -> Option<MemoryFileInfo> {
        let raw = fs::read_to_string(path).ok()?;
        let frontmatter = parse_frontmatter(&raw).ok()?;
        let mtime = fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .map(mtime_ms)
            .ok();
        let memory_type = self.classify_path(directory, path);
        let is_auto = matches!(memory_type, MemoryType::AutoMem | MemoryType::AgentMemory);
        let recall_count = if is_auto {
            let stats_dir = if memory_type == MemoryType::AutoMem {
                self.config.auto_memory_dir(directory)
            } else {
                path.parent().map(Path::to_path_buf).unwrap_or_default()
            };
            let stats = self.read_stats_map(&stats_dir);
            let relative = path.strip_prefix(&stats_dir).ok().map(|relative| {
                relative
                    .components()
                    .filter_map(|component| match component {
                        std::path::Component::Normal(part) => {
                            Some(part.to_string_lossy().into_owned())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            });
            let count = relative
                .as_deref()
                .and_then(|key| stats.get(key))
                .or_else(|| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .and_then(|name| stats.get(name))
                })
                .map_or(0_i64, |entry| i64::from(entry.recall_count.max(0)));
            Some(count)
        } else {
            None
        };
        Some(MemoryFileInfo {
            path: path.to_string_lossy().into_owned(),
            r#type: memory_type,
            content: processed_content(&raw),
            parent: None,
            globs: frontmatter.globs,
            content_differs_from_disk: None,
            raw_content: None,
            mtime_ms: mtime,
            recall_count,
        })
    }

    /// List discovered memory files with pagination.
    pub fn list_memory_files(
        &self,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError> {
        if limit.is_some_and(|value| value > MAX_FILE_LIMIT) {
            return Err(MemoryError::Internal(format!(
                "memory file limit exceeds {MAX_FILE_LIMIT}"
            )));
        }
        let config = self.effective_config_for_directory(directory);
        let stats = self.stats.clone();
        let stats_reader = move |path: &Path| {
            stats
                .as_ref()
                .and_then(|service| service.read_memory_stats(&path.to_string_lossy()).ok())
                .unwrap_or_default()
        };
        let all = discover_with_stats(
            &config,
            directory,
            config.settings.include_conditional,
            &stats_reader,
        );
        let total = all.len();
        let offset_usize = usize::try_from(offset.unwrap_or(0)).unwrap_or(usize::MAX);
        let sliced: Vec<MemoryFileInfo> = match limit {
            Some(limit) => all
                .into_iter()
                .skip(offset_usize)
                .take(usize::try_from(limit).unwrap_or(0))
                .collect(),
            None => all.into_iter().skip(offset_usize).collect(),
        };
        let has_more = offset_usize.saturating_add(sliced.len()) < total;
        Ok(MemoryFilesResult {
            files: sliced,
            total: u32::try_from(total).unwrap_or(u32::MAX),
            offset: offset.unwrap_or(0),
            limit,
            has_more,
        })
    }

    /// Get one memory file relative to a directory.
    pub fn get_memory_file(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        if filename.trim().is_empty() {
            return Err(MemoryError::PathForbidden("empty filename".into()));
        }
        let root = Path::new(directory);
        let relative = Path::new(filename);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            let resolved = normalize_path(&root.join(relative));
            if !is_within_directory(&resolved, root) {
                return Err(MemoryError::PathForbidden(
                    "memory path escapes directory".into(),
                ));
            }
        }
        let resolved = normalize_path(&root.join(relative));
        if !is_within_directory(&resolved, root) {
            return Err(MemoryError::PathForbidden(
                "memory path escapes directory".into(),
            ));
        }
        let effective = self.with_config(self.effective_config_for_directory(directory));
        effective.file_info(directory, &resolved).ok_or_else(|| {
            MemoryError::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "memory file unavailable",
            ))
        })
    }

    /// Delete one memory file if it is in the delete whitelist.
    pub fn delete_memory_file(&self, directory: &str, filename: &str) -> Result<(), MemoryError> {
        if filename.trim().is_empty() {
            return Err(MemoryError::PathForbidden("empty path".into()));
        }
        let raw = Path::new(filename);
        let target = if raw.is_absolute() {
            normalize_path(raw)
        } else {
            normalize_path(&Path::new(directory).join(raw))
        };
        let config = self.effective_config_for_directory(directory);
        if !is_deletable_memory_path(&target.to_string_lossy(), directory, &config) {
            return Err(MemoryError::PathForbidden(
                "memory path is not deletable".into(),
            ));
        }
        if !target.exists() {
            return Err(MemoryError::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "memory file not found",
            )));
        }
        if !target.is_file() {
            return Err(MemoryError::PathForbidden(
                "memory path is not a file".into(),
            ));
        }
        fs::remove_file(&target)?;
        let memory_dir = target
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file_name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        if let Some(stats) = &self.stats
            && let Err(error) = stats.remove_memory_stat(&memory_dir, &file_name)
        {
            agent_telemetry::event!(Warn, "memory_delete_stats_cleanup_failed");
            warn!(error = %error.kind(), "memory_delete_stats_cleanup_failed");
        }
        self.events.emit_delete(MemoryDeletePayload {
            memory_dir,
            filename: file_name,
            reason: "user_delete".into(),
        });
        agent_telemetry::event!(Debug, "memory_file_deleted");
        debug!("memory_file_deleted");
        Ok(())
    }

    /// Detect managed memory paths using this workspace configuration.
    pub fn is_memory_file(&self, file_path: &str) -> Result<bool, MemoryError> {
        if detect_memory_file(file_path) {
            return Ok(true);
        }
        if let Some(auto_dir) = &self.config.auto_memory_dir
            && is_within_directory(Path::new(file_path), auto_dir)
        {
            return Ok(true);
        }
        Ok(false)
    }

    /// Detect managed memory directories.
    pub fn is_memory_directory(&self, path: &str) -> Result<bool, MemoryError> {
        Ok(crate::memory_workspace::detect::is_memory_directory(path))
    }

    /// Detect auto-managed memory patterns.
    pub fn is_auto_managed_memory_pattern(&self, pattern: &str) -> Result<bool, MemoryError> {
        Ok(crate::memory_workspace::detect::is_auto_managed_memory_pattern(pattern))
    }

    /// Detect shell commands targeting managed memory paths.
    pub fn is_shell_command_targeting_memory(&self, command: &str) -> Result<bool, MemoryError> {
        Ok(crate::memory_workspace::detect::is_shell_command_targeting_memory(command))
    }

    /// Build memory prompt section for a directory.
    pub fn build_memory_prompt(&self, memory_dir: &str, display_name: &str) -> String {
        build_memory_prompt(memory_dir, display_name)
    }

    /// Scan memory directory headers.
    pub fn scan_memory_files(
        &self,
        memory_dir: &str,
        options: &ScanOptions,
    ) -> Result<MemoryScanResult, MemoryError> {
        let stats = if options.include_stats.unwrap_or(true) {
            self.read_stats_map(Path::new(memory_dir))
        } else {
            MemoryStats::new()
        };
        scan_memory_files_with_status(memory_dir, options, &stats)
    }

    /// Resolve the auto-memory directory for a request directory.
    pub fn resolve_memory_dir(&self, directory: &str) -> Result<String, MemoryError> {
        Ok(self
            .effective_config_for_directory(directory)
            .auto_memory_dir(directory)
            .to_string_lossy()
            .into_owned())
    }

    /// Evaluate the model write gate.
    pub fn can_use_tool(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        auto_mem_dir: &str,
    ) -> MemoryToolDecision {
        can_use_tool(tool_name, input, auto_mem_dir)
    }

    /// Validate `MEMORY.md` for a directory.
    pub fn validate_memory_index(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        validate_memory_index(memory_dir)
    }

    /// Delete whitelist helper for this configuration.
    pub fn is_deletable_path(&self, path: &str, directory: &str) -> bool {
        let config = self.effective_config_for_directory(directory);
        is_deletable_memory_path(path, directory, &config)
    }

    /// Build the memory prompt section for the auto-memory directory of `directory`.
    pub fn build_prompt_for_directory(&self, directory: &str) -> String {
        let memory_dir = self
            .effective_config_for_directory(directory)
            .auto_memory_dir(directory);
        build_memory_prompt(&memory_dir.to_string_lossy(), "auto memory")
    }
}

impl MemoryWorkspaceApi for MemoryWorkspace {
    fn list_memory_files(
        &self,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError> {
        MemoryWorkspace::list_memory_files(self, directory, limit, offset)
    }

    fn get_memory_file(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        MemoryWorkspace::get_memory_file(self, directory, filename)
    }

    fn delete_memory_file(&self, directory: &str, filename: &str) -> Result<(), MemoryError> {
        MemoryWorkspace::delete_memory_file(self, directory, filename)
    }

    fn is_memory_file(&self, file_path: &str) -> Result<bool, MemoryError> {
        MemoryWorkspace::is_memory_file(self, file_path)
    }

    fn build_memory_prompt(&self, memory_dir: &str, display_name: &str) -> String {
        MemoryWorkspace::build_memory_prompt(self, memory_dir, display_name)
    }

    fn scan_memory_files(
        &self,
        memory_dir: &str,
        options: &ScanOptions,
    ) -> Result<MemoryScanResult, MemoryError> {
        MemoryWorkspace::scan_memory_files(self, memory_dir, options)
    }

    fn resolve_memory_dir(&self, directory: &str) -> Result<String, MemoryError> {
        MemoryWorkspace::resolve_memory_dir(self, directory)
    }

    fn can_use_tool(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        auto_mem_dir: &str,
    ) -> MemoryToolDecision {
        MemoryWorkspace::can_use_tool(self, tool_name, input, auto_mem_dir)
    }
}
