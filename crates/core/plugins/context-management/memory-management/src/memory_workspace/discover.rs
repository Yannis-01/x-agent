//! Seven-stage memory file discovery for the workspace panel.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use context_management_contracts::memory::{MemoryFileInfo, MemoryStats, MemoryType};

use crate::memory_workspace::{
    config::{MemoryWorkspaceConfig, absolute_directory, git_roots},
    detect::path_key,
    frontmatter::{parse_frontmatter, processed_content},
    instructions::{
        compat_instruction_files, compat_rule_dir, effective_layer_is_persistent,
        layer_instruction_files, layer_rule_dirs, local_instruction_files,
        project_instruction_files, project_rule_dirs,
    },
    scan::mtime_ms,
};

struct Discovery<'a> {
    config: &'a MemoryWorkspaceConfig,
    directory: &'a str,
    stats_for: &'a dyn Fn(&Path) -> MemoryStats,
    files: Vec<MemoryFileInfo>,
    processed: HashSet<String>,
    conditional: HashSet<String>,
    stats_cache: HashMap<PathBuf, MemoryStats>,
    include_conditional: bool,
    auto_dir: PathBuf,
}

impl<'a> Discovery<'a> {
    fn external_allowed(&self, is_user: bool) -> bool {
        // AR-WS-FP05: User-layer external includes are always allowed; all
        // other layers require the request directory's project approval. The
        // flag defaults to false (fail-closed) when approval cannot be read.
        is_user || self.config.include_external || self.config.settings.include_external
    }

    fn stats(&mut self, directory: &Path) -> MemoryStats {
        if let Some(cached) = self.stats_cache.get(directory) {
            return cached.clone();
        }
        let stats = (self.stats_for)(directory);
        self.stats_cache
            .insert(directory.to_path_buf(), stats.clone());
        stats
    }

    fn recall_count(&mut self, path: &Path, memory_type: MemoryType) -> Option<i64> {
        let stats_dir = match memory_type {
            MemoryType::AutoMem => self.auto_dir.clone(),
            MemoryType::AgentMemory => path.parent().map(Path::to_path_buf)?,
            _ => return None,
        };
        let stats = self.stats(&stats_dir);
        let relative = path.strip_prefix(&stats_dir).ok().map(|relative| {
            relative
                .components()
                .filter_map(|component| match component {
                    std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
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
    }

    fn add_file(
        &mut self,
        path: &Path,
        memory_type: MemoryType,
        parent: Option<String>,
        external_allowed: bool,
        conditional_pass: bool,
    ) {
        if !path.is_file() {
            return;
        }
        if crate::memory_workspace::env_access::is_truthy("CODEAGENT3_DISABLE_AGENTS_MDS")
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.eq_ignore_ascii_case("AGENTS.md")
                        || name.eq_ignore_ascii_case("AGENTS.local.md")
                })
        {
            return;
        }
        let key = path_key(path);
        let inserted = if conditional_pass {
            self.conditional.insert(key)
        } else {
            self.processed.insert(key)
        };
        if !inserted {
            return;
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        let frontmatter = match parse_frontmatter(&raw) {
            Ok(frontmatter) => frontmatter,
            Err(_) => return,
        };
        let content = processed_content(&raw);
        let mtime_ms = fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .map(mtime_ms)
            .ok();
        let recall_count = self.recall_count(path, memory_type);
        self.files.push(MemoryFileInfo {
            path: path.to_string_lossy().into_owned(),
            r#type: memory_type,
            content,
            parent,
            globs: frontmatter.globs,
            content_differs_from_disk: None,
            raw_content: None,
            mtime_ms,
            recall_count,
        });
        if external_allowed {
            self.add_external_includes(path, &raw, memory_type);
        }
    }

    fn add_external_includes(&mut self, source: &Path, raw: &str, memory_type: MemoryType) {
        let Some(parent) = source.parent() else {
            return;
        };
        let includes: Vec<String> = raw
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("@include external ")
                    .map(str::trim)
                    .filter(|target| !target.is_empty())
                    .map(str::to_owned)
            })
            .collect();
        for target in includes {
            let target_path = Path::new(&target);
            let resolved = if target_path.is_absolute() {
                target_path.to_path_buf()
            } else {
                parent.join(target_path)
            };
            let key = path_key(&resolved);
            if self.processed.contains(&key) || self.conditional.contains(&key) {
                continue;
            }
            self.add_file(
                &resolved,
                memory_type,
                Some(source.to_string_lossy().into_owned()),
                false,
                false,
            );
        }
    }

    fn scan_rules(&mut self, directory: &Path, memory_type: MemoryType, is_user: bool) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let external_allowed = self.external_allowed(is_user);
        let mut conditional_paths = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if !extension.eq_ignore_ascii_case("md") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(frontmatter) = parse_frontmatter(&raw) else {
                continue;
            };
            if frontmatter.globs.is_some()
                && !effective_layer_is_persistent(frontmatter.kind, frontmatter.layer)
            {
                conditional_paths.push(path);
            } else {
                self.add_file(&path, memory_type, None, external_allowed, false);
            }
        }
        if self.include_conditional {
            for path in conditional_paths {
                self.add_file(&path, memory_type, None, external_allowed, true);
            }
        }
    }

    fn scan_layer_dir(&mut self, directory: &Path, memory_type: MemoryType, is_user: bool) {
        if !directory.is_dir() {
            return;
        }
        let external_allowed = self.external_allowed(is_user);
        for candidate in layer_instruction_files(directory) {
            self.add_file(&candidate, memory_type, None, external_allowed, false);
        }
        for rules in layer_rule_dirs(directory) {
            self.scan_rules(&rules, memory_type, is_user);
        }
    }

    fn scan_managed_and_user(&mut self) {
        let managed = self.config.managed_dir();
        let managed_external = self.external_allowed(false);
        for candidate in layer_instruction_files(&managed) {
            self.add_file(
                &candidate,
                MemoryType::Managed,
                None,
                managed_external,
                false,
            );
        }
        for rules in layer_rule_dirs(&managed) {
            self.scan_rules(&rules, MemoryType::Managed, false);
        }

        if !self.config.settings.user_settings_enabled {
            return;
        }
        let user = self.config.user_dir();
        let user_external = self.external_allowed(true);
        for candidate in layer_instruction_files(&user) {
            self.add_file(&candidate, MemoryType::User, None, user_external, false);
        }
        for rules in layer_rule_dirs(&user) {
            self.scan_rules(&rules, MemoryType::User, true);
        }
        let compat = self.config.home_dir().join(".claude");
        for candidate in compat_instruction_files(&compat) {
            self.add_file(&candidate, MemoryType::User, None, user_external, false);
        }
        self.scan_rules(&compat_rule_dir(&compat), MemoryType::User, true);
    }

    fn scan_additional_assets(&mut self) {
        if !self.config.settings.additional_settings_enabled {
            return;
        }
        let Some(directory) = self.config.additional_assets_dir() else {
            return;
        };
        self.scan_layer_dir(&directory, MemoryType::Additional, false);
    }

    fn skip_project_for_worktree(
        &self,
        ancestor_key: &str,
        git_root_key: &str,
        canonical_key: &str,
    ) -> bool {
        if git_root_key == canonical_key {
            return false;
        }
        ancestor_key == canonical_key
            || (ancestor_key.starts_with(canonical_key)
                && git_root_key.starts_with(ancestor_key)
                && ancestor_key != git_root_key)
    }

    fn scan_project_and_local(&mut self) {
        let start = absolute_directory(Path::new(self.directory));
        let (git_root, canonical_root) = git_roots(&start);
        let git_root = git_root.unwrap_or_else(|| start.clone());
        let git_root_key = path_key(&git_root);
        let canonical_key = path_key(&canonical_root);
        let external_allowed = self.external_allowed(false);
        let project_enabled = self.config.settings.project_settings_enabled;
        let local_enabled = self.config.settings.local_settings_enabled;
        for ancestor in start.ancestors() {
            let key = path_key(ancestor);
            let skip_project = self.skip_project_for_worktree(&key, &git_root_key, &canonical_key);
            if project_enabled && !skip_project {
                for candidate in project_instruction_files(ancestor) {
                    self.add_file(
                        &candidate,
                        MemoryType::Project,
                        None,
                        external_allowed,
                        false,
                    );
                }
                for rules in project_rule_dirs(ancestor) {
                    self.scan_rules(&rules, MemoryType::Project, false);
                }
            }
            if local_enabled {
                for candidate in local_instruction_files(ancestor) {
                    self.add_file(&candidate, MemoryType::Local, None, external_allowed, false);
                }
            }
        }
    }

    fn scan_additional_directories(&mut self) {
        if !self.config.additional_directories_enabled() {
            return;
        }
        let directories = self.config.additional_directories.clone();
        for directory in directories {
            self.scan_layer_dir(&directory, MemoryType::Additional, false);
        }
    }

    fn add_auto_mem_file(&mut self, path: &Path, parent: Option<String>) {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if file_name.eq_ignore_ascii_case("MEMORY.md") {
            self.add_file(
                path,
                MemoryType::AutoMem,
                parent,
                self.external_allowed(false),
                false,
            );
            return;
        }
        self.add_file(
            path,
            MemoryType::AutoMem,
            parent,
            self.external_allowed(false),
            false,
        );
    }

    fn scan_auto_mem(&mut self) {
        if !self.auto_dir.is_dir() {
            return;
        }
        self.add_auto_mem_file(&self.auto_dir.join("MEMORY.md"), None);
        let mut pending = vec![(self.auto_dir.clone(), 0_usize)];
        while let Some((directory, depth)) = pending.pop() {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name.eq_ignore_ascii_case(".archive") {
                    continue;
                }
                let path = entry.path();
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_dir() {
                    if depth < 3_usize {
                        pending.push((path, depth + 1_usize));
                    }
                    continue;
                }
                if !file_type.is_file() || name.eq_ignore_ascii_case("MEMORY.md") {
                    continue;
                }
                let extension = path
                    .extension()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default();
                if extension.eq_ignore_ascii_case("md") {
                    self.add_auto_mem_file(&path, None);
                }
            }
        }
    }

    fn scan_agent_tree(&mut self, root: &Path) {
        if !root.is_dir() {
            return;
        }
        let Ok(agents) = fs::read_dir(root) else {
            return;
        };
        for agent in agents.flatten() {
            let agent_dir = agent.path();
            if !agent_dir.is_dir() {
                continue;
            }
            let mut pending = vec![agent_dir];
            while let Some(directory) = pending.pop() {
                let Ok(entries) = fs::read_dir(&directory) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    let Ok(file_type) = entry.file_type() else {
                        continue;
                    };
                    if file_type.is_dir() {
                        pending.push(path);
                    } else if file_type.is_file() && name.to_ascii_lowercase().ends_with(".md") {
                        self.add_file(
                            &path,
                            MemoryType::AgentMemory,
                            None,
                            self.external_allowed(false),
                            false,
                        );
                    }
                }
            }
        }
    }

    fn scan_agent_memory(&mut self) {
        let user_root = self.config.memory_base().join("agent-memory");
        self.scan_agent_tree(&user_root);
        let project_root = self
            .config
            .project_config_dir(self.directory)
            .join("agent-memory");
        self.scan_agent_tree(&project_root);
    }
}

pub(crate) fn discover_with_stats(
    config: &MemoryWorkspaceConfig,
    directory: &str,
    include_conditional: bool,
    stats_for: &dyn Fn(&Path) -> MemoryStats,
) -> Vec<MemoryFileInfo> {
    let auto_dir = config.auto_memory_dir(directory);
    let mut discovery = Discovery {
        config,
        directory,
        stats_for,
        files: Vec::new(),
        processed: HashSet::new(),
        conditional: HashSet::new(),
        stats_cache: HashMap::new(),
        include_conditional,
        auto_dir,
    };
    discovery.scan_managed_and_user();
    discovery.scan_additional_assets();
    discovery.scan_project_and_local();
    discovery.scan_additional_directories();
    discovery.scan_auto_mem();
    discovery.scan_agent_memory();
    discovery.files
}

/// Discover memory files without statistics.
pub fn discover_memory_files(
    config: &MemoryWorkspaceConfig,
    directory: &str,
    include_conditional: bool,
) -> Vec<MemoryFileInfo> {
    discover_with_stats(config, directory, include_conditional, &|_| {
        MemoryStats::new()
    })
}
