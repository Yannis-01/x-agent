//! Global memory service implementation.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use context_management_contracts::{
    SessionId,
    memory::{MemoryError, MemoryFileInfo, MemoryGlobalApi, MemoryType},
    session::AttachmentMessage,
};

use crate::memory_global::{
    config::MemoryGlobalConfig,
    discover::{
        discover_global_files, discover_global_files_with_approval, normalize_path, path_key,
        within_directory,
    },
    frontmatter::{parse_frontmatter, processed_content},
};
use crate::memory_workspace::instructions::{
    ATTACHMENT_GLOBAL_INSTRUCTIONS, instruction_attachment, is_rule_file_path,
    rule_file_is_persistent,
};

/// Legacy context-prompt section name retained for compatibility.
pub const AGENTS_MD_SECTION_NAME: &str = "agents_md";
/// Legacy context-prompt section priority retained for compatibility.
pub const AGENTS_MD_SECTION_PRIORITY: u32 = 110_u32;

/// Global memory service.
#[derive(Debug, Clone)]
pub struct MemoryGlobal {
    config: MemoryGlobalConfig,
    instructions_surfaced: Arc<Mutex<HashSet<SessionId>>>,
}

impl MemoryGlobal {
    /// Create a service with the given configuration.
    pub fn new(config: MemoryGlobalConfig) -> Self {
        Self {
            config,
            instructions_surfaced: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Current configuration.
    pub fn config(&self) -> &MemoryGlobalConfig {
        &self.config
    }

    /// List discovered global memories.
    pub fn list_global_memories(
        &self,
        _workspace_id: Option<&str>,
    ) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        Ok(discover_global_files(&self.config))
    }

    /// List global memories with a request-directory approval override.
    pub fn list_global_memories_with_approval(
        &self,
        _workspace_id: Option<&str>,
        include_external: Option<bool>,
    ) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        Ok(discover_global_files_with_approval(
            &self.config,
            include_external,
        ))
    }

    /// Read one global memory file by absolute or relative path.
    pub fn get_global_memory(
        &self,
        workspace_id: Option<&str>,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        if filename.trim().is_empty() {
            return Err(MemoryError::PathForbidden(
                "empty global memory filename".into(),
            ));
        }
        let files = self.list_global_memories(workspace_id)?;
        let candidate = resolve_memory_path(&self.config, filename)?;
        if let Some(found) = files
            .iter()
            .find(|file| path_key(Path::new(&file.path)) == path_key(&candidate))
        {
            return Ok(found.clone());
        }
        if !candidate.is_file() {
            return Err(MemoryError::Io(
                context_management_contracts::memory::IoError {
                    kind: "notfound".into(),
                    message: "global memory file not found".into(),
                },
            ));
        }
        let raw = fs::read_to_string(&candidate)?;
        let frontmatter = parse_frontmatter(&raw).map_err(MemoryError::Internal)?;
        let memory_type = if within_directory(&candidate, &self.config.managed_dir()) {
            MemoryType::Managed
        } else {
            MemoryType::User
        };
        Ok(MemoryFileInfo {
            path: candidate.to_string_lossy().into_owned(),
            r#type: memory_type,
            content: processed_content(&raw),
            parent: None,
            globs: frontmatter.globs,
            content_differs_from_disk: None,
            raw_content: None,
            mtime_ms: None,
            recall_count: None,
        })
    }

    /// Build the `agentsMd` section from all global memory files.
    pub fn build_agents_md_section(&self, workspace_id: Option<&str>) -> String {
        self.build_agents_md_section_with_approval(workspace_id, None)
    }

    /// Build the `agentsMd` section using a request-directory approval override.
    pub fn build_agents_md_section_with_approval(
        &self,
        workspace_id: Option<&str>,
        include_external: Option<bool>,
    ) -> String {
        let Ok(files) = self.list_global_memories_with_approval(workspace_id, include_external)
        else {
            return String::new();
        };
        let sections: Vec<String> = files
            .into_iter()
            .filter(|file| matches!(file.r#type, MemoryType::Managed | MemoryType::User))
            .map(|file| file.content.trim().to_owned())
            .filter(|content| !content.is_empty())
            .collect();
        sections.join("\n\n")
    }

    /// Whether a path belongs to the Managed protected directory.
    pub fn is_managed_memory_path(&self, path: &str) -> bool {
        self.config.is_managed_path(path)
    }

    /// Collect Managed/User base instruction attachments, deduplicated per session.
    pub fn collect_instruction_attachments(
        &self,
        session_id: &SessionId,
        include_external: Option<bool>,
    ) -> Vec<AttachmentMessage> {
        {
            let mut surfaced = self
                .instructions_surfaced
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !surfaced.insert(session_id.clone()) {
                return Vec::new();
            }
        }
        let files = self.base_instruction_files_with_approval(include_external);
        files
            .iter()
            .filter_map(|file| instruction_attachment(ATTACHMENT_GLOBAL_INSTRUCTIONS, file))
            .collect()
    }

    /// Clear per-session instruction injection state (session close).
    pub fn reset_instruction_session(&self, session_id: &SessionId) {
        self.instructions_surfaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session_id);
    }

    fn base_instruction_files_with_approval(
        &self,
        include_external: Option<bool>,
    ) -> Vec<MemoryFileInfo> {
        let Ok(files) = self.list_global_memories_with_approval(None, include_external) else {
            return Vec::new();
        };
        files
            .into_iter()
            .filter(|file| matches!(file.r#type, MemoryType::Managed | MemoryType::User))
            .filter(|file| !file.content.trim().is_empty())
            .filter(|file| !is_conditional_global_rule(file))
            .collect()
    }
}

fn is_conditional_global_rule(file: &MemoryFileInfo) -> bool {
    let path = Path::new(&file.path);
    is_rule_file_path(path) && file.globs.is_some() && !rule_file_is_persistent(path)
}

impl MemoryGlobalApi for MemoryGlobal {
    fn list_global_memories(
        &self,
        workspace_id: Option<&str>,
    ) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        self.list_global_memories(workspace_id)
    }

    fn get_global_memory(
        &self,
        workspace_id: Option<&str>,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        self.get_global_memory(workspace_id, filename)
    }

    fn build_agents_md_section(&self, workspace_id: Option<&str>) -> String {
        self.build_agents_md_section(workspace_id)
    }

    fn is_managed_memory_path(&self, path: &str) -> bool {
        self.is_managed_memory_path(path)
    }
}

impl MemoryGlobalConfig {
    /// Managed path predicate using this configuration.
    pub fn is_managed_path(&self, path: &str) -> bool {
        is_managed_memory_path(&self.managed_dir(), path)
    }
}

/// Whether a path lies inside the managed memory directory after normalization.
pub fn is_managed_memory_path(managed_dir: &Path, path: &str) -> bool {
    if path.trim().is_empty() {
        return false;
    }
    within_directory(&normalize_path(Path::new(path)), managed_dir)
}

fn resolve_memory_path(
    config: &MemoryGlobalConfig,
    filename: &str,
) -> Result<PathBuf, MemoryError> {
    let raw = Path::new(filename);
    let managed = config.managed_dir();
    let user = config.user_dir();
    let compat = config.home_dir().join(".claude");
    if raw.is_absolute() {
        let candidate = normalize_path(raw);
        let inside_managed = within_directory(&candidate, &managed);
        let inside_user =
            within_directory(&candidate, &user) || within_directory(&candidate, &compat);
        if !inside_managed && !inside_user {
            return Err(MemoryError::PathForbidden(
                "global memory path escapes managed/user roots".into(),
            ));
        }
        return Ok(candidate);
    }
    if raw.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return Err(MemoryError::PathForbidden(
            "global memory path escapes allowed roots".into(),
        ));
    }
    let candidates = [
        normalize_path(&user.join(raw)),
        normalize_path(&managed.join(raw)),
        normalize_path(&compat.join(raw)),
    ];
    for candidate in &candidates {
        let inside_managed = within_directory(candidate, &managed);
        let inside_user =
            within_directory(candidate, &user) || within_directory(candidate, &compat);
        if (inside_managed || inside_user) && candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Ok(candidates[0].clone())
}
