//! User-scope agent memory project snapshot handling.

use std::{
    fs,
    path::{Path, PathBuf},
};

use context_management_contracts::memory::{
    AgentMemoryScope, CustomAgentDefinition, MemoryError, PendingSnapshotUpdate, SnapshotAction,
    SnapshotCheckResult, SnapshotMeta, SyncedMeta,
};
use tracing::{debug, info, warn};

use crate::memory_agents::{
    config::MemoryAgentsConfig,
    path::{project_config_dir, resolve_memory_dir},
    prompt::validate_memory_index,
};

/// Snapshot port held by the agent domain; default implementation lives in this plugin.
pub trait AgentMemorySnapshotPort: Send + Sync {
    /// Check the snapshot state for one agent.
    fn check_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<SnapshotCheckResult, MemoryError>;
    /// Initialize local memory from the project snapshot.
    fn initialize_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        snapshot_timestamp: &str,
    ) -> Result<(), MemoryError>;
    /// Check and initialize snapshots for custom agent definitions.
    fn initialize_snapshots(
        &self,
        agents: Vec<CustomAgentDefinition>,
        directory: &str,
    ) -> Result<Vec<CustomAgentDefinition>, MemoryError>;
}

fn sanitize_agent(agent_type: &str) -> Result<String, MemoryError> {
    crate::memory_agents::path::sanitize_agent_type_for_path(agent_type)
}

pub(crate) fn snapshot_dir_for_agent(
    agent_type: &str,
    directory: &str,
) -> Result<PathBuf, MemoryError> {
    let sanitized = sanitize_agent(agent_type)?;
    Ok(project_config_dir(directory)
        .join("agent-memory-snapshots")
        .join(sanitized))
}

fn has_markdown_files(directory: &Path) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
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
            if has_markdown_files(&path) {
                return true;
            }
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            return true;
        }
    }
    false
}

pub(crate) fn check_agent_memory_snapshot(
    config: &MemoryAgentsConfig,
    agent_type: &str,
    scope: AgentMemoryScope,
    directory: &str,
) -> Result<SnapshotCheckResult, MemoryError> {
    if scope != AgentMemoryScope::User {
        return Ok(SnapshotCheckResult::default());
    }
    let snapshot_dir = snapshot_dir_for_agent(agent_type, directory)?;
    let snapshot_meta_path = snapshot_dir.join("snapshot.json");
    let Ok(snapshot_text) = fs::read_to_string(&snapshot_meta_path) else {
        return Ok(SnapshotCheckResult::default());
    };
    let Ok(snapshot_meta) = serde_json::from_str::<SnapshotMeta>(&snapshot_text) else {
        return Ok(SnapshotCheckResult::default());
    };
    let local_dir = resolve_memory_dir(config, agent_type, scope, directory)?;
    if !local_dir.is_dir() || !has_markdown_files(&local_dir) {
        return Ok(SnapshotCheckResult {
            action: SnapshotAction::Initialize,
            snapshot_timestamp: Some(snapshot_meta.updated_at),
        });
    }
    let synced_path = local_dir.join(".snapshot-synced.json");
    let synced = fs::read_to_string(&synced_path)
        .ok()
        .and_then(|text| serde_json::from_str::<SyncedMeta>(&text).ok());
    let needs_update = match synced {
        Some(meta) => meta.synced_from.trim() < snapshot_meta.updated_at.trim(),
        None => true,
    };
    if needs_update {
        Ok(SnapshotCheckResult {
            action: SnapshotAction::PromptUpdate,
            snapshot_timestamp: Some(snapshot_meta.updated_at),
        })
    } else {
        Ok(SnapshotCheckResult::default())
    }
}

pub(crate) fn initialize_from_snapshot(
    config: &MemoryAgentsConfig,
    agent_type: &str,
    scope: AgentMemoryScope,
    directory: &str,
    snapshot_timestamp: &str,
) -> Result<(), MemoryError> {
    if scope != AgentMemoryScope::User {
        return Ok(());
    }
    let local_dir = resolve_memory_dir(config, agent_type, scope, directory)?;
    fs::create_dir_all(&local_dir)?;
    let snapshot_dir = snapshot_dir_for_agent(agent_type, directory)?;
    let entries = fs::read_dir(&snapshot_dir);
    let mut copied = 0_usize;
    match entries {
        Ok(entries) => {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().eq_ignore_ascii_case("snapshot.json") {
                    continue;
                }
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if !file_type.is_file() {
                    continue;
                }
                let target = local_dir.join(&name);
                match fs::copy(entry.path(), target) {
                    Ok(_) => copied = copied.saturating_add(1_usize),
                    Err(error) => {
                        agent_telemetry::event!(Warn, "agent_memory_snapshot_copy_failed");
                        warn!(error = %error, "agent_memory_snapshot_copy_failed");
                    }
                }
            }
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "agent_memory_snapshot_dir_read_failed");
            warn!(error = %error, "agent_memory_snapshot_dir_read_failed");
        }
    }
    let synced = SyncedMeta {
        synced_from: snapshot_timestamp.to_owned(),
    };
    match serde_json::to_vec_pretty(&synced) {
        Ok(bytes) => {
            if let Err(error) = fs::write(local_dir.join(".snapshot-synced.json"), bytes) {
                agent_telemetry::event!(Warn, "agent_memory_snapshot_sync_meta_failed");
                warn!(error = %error, "agent_memory_snapshot_sync_meta_failed");
            }
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "agent_memory_snapshot_sync_meta_failed");
            warn!(error = %error, "agent_memory_snapshot_sync_meta_failed")
        }
    }
    if let Err(error) = validate_memory_index(&local_dir) {
        agent_telemetry::event!(Warn, "agent_memory_snapshot_index_validate_failed");
        warn!(
            error = error.kind(),
            "agent_memory_snapshot_index_validate_failed"
        );
    }
    info!(
        target: "codeagent_memory_agents",
        agent_type = %agent_type,
        files_copied = copied,
        "agent_memory_snapshot_initialized"
    );
    Ok(())
}

fn snapshot_action_name(action: SnapshotAction) -> &'static str {
    match action {
        SnapshotAction::None => "none",
        SnapshotAction::Initialize => "initialize",
        SnapshotAction::PromptUpdate => "prompt-update",
    }
}

fn log_snapshot_action(agent_type: &str, action: SnapshotAction, timestamp: Option<&str>) {
    match action {
        SnapshotAction::None => debug!(
            target: "codeagent_memory_agents",
            agent_type = %agent_type,
            action = snapshot_action_name(action),
            "agent_memory_snapshot_checked"
        ),
        SnapshotAction::Initialize | SnapshotAction::PromptUpdate => info!(
            target: "codeagent_memory_agents",
            agent_type = %agent_type,
            action = snapshot_action_name(action),
            snapshot_timestamp = timestamp.unwrap_or_default(),
            "agent_memory_snapshot_checked"
        ),
    }
}

/// Check and initialize snapshots for custom agent definitions (only `user` scope).
pub fn initialized_agent_memory_snapshots(
    config: &MemoryAgentsConfig,
    agents: &[CustomAgentDefinition],
    directory: &str,
) -> Result<Vec<CustomAgentDefinition>, MemoryError> {
    if !config.auto_memory_enabled() {
        return Ok(agents.to_vec());
    }
    let mut output = Vec::with_capacity(agents.len());
    for agent in agents {
        let mut updated = agent.clone();
        if agent.memory != Some(AgentMemoryScope::User) {
            output.push(updated);
            continue;
        }
        let check = check_agent_memory_snapshot(
            config,
            &agent.agent_type,
            AgentMemoryScope::User,
            directory,
        )?;
        log_snapshot_action(
            &agent.agent_type,
            check.action,
            check.snapshot_timestamp.as_deref(),
        );
        match check.action {
            SnapshotAction::Initialize => {
                if let Some(timestamp) = check.snapshot_timestamp.as_deref() {
                    initialize_from_snapshot(
                        config,
                        &agent.agent_type,
                        AgentMemoryScope::User,
                        directory,
                        timestamp,
                    )?;
                }
            }
            SnapshotAction::PromptUpdate => {
                updated.pending_snapshot_update = check
                    .snapshot_timestamp
                    .map(|snapshot_timestamp| PendingSnapshotUpdate { snapshot_timestamp });
            }
            SnapshotAction::None => {}
        }
        output.push(updated);
    }
    Ok(output)
}
