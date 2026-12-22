//! Four-item propagation from original workspace into newly created worktree.

use super::config::WorktreeSettings;
use context_management_contracts::session::session_worktree::WorktreeError;
use std::path::{Component, Path, PathBuf};

const LOG_TARGET: &str = "codeagent_session_worktree";

pub fn propagate_worktree_assets(
    original_cwd: &Path,
    worktree_path: &Path,
    settings: &WorktreeSettings,
) -> Result<(), WorktreeError> {
    copy_local_settings(original_cwd, worktree_path)?;
    copy_hooks_path_assets(original_cwd, worktree_path);
    symlink_directories(original_cwd, worktree_path, &settings.symlink_directories);
    copy_worktreeinclude(original_cwd, worktree_path)?;
    Ok(())
}

fn copy_local_settings(original_cwd: &Path, worktree_path: &Path) -> Result<(), WorktreeError> {
    for rel in [
        Path::new(".cac").join("settings.local.json"),
        Path::new(".codeagent").join("settings.local.json"),
    ] {
        let src = original_cwd.join(&rel);
        let dst = worktree_path.join(&rel);
        if src.is_file() && !dst.exists() {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| WorktreeError::Io(e.to_string()))?;
            }
            std::fs::copy(&src, &dst).map_err(|e| WorktreeError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

fn copy_hooks_path_assets(original_cwd: &Path, worktree_path: &Path) {
    let settings_candidates = [
        original_cwd.join(".cac").join("settings.local.json"),
        original_cwd.join(".cac").join("settings.json"),
    ];
    for settings_path in settings_candidates {
        let Ok(raw) = std::fs::read_to_string(&settings_path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let hooks_rel = json
            .get("model-core")
            .and_then(|v| v.get("hooksPath"))
            .or_else(|| json.get("hooksPath"))
            .and_then(serde_json::Value::as_str);
        if let Some(rel_str) = hooks_rel
            && let Some(rel) = validate_safe_relative(rel_str)
        {
            let src = original_cwd.join(&rel);
            let dst = worktree_path.join(&rel);
            if src.is_dir() && !dst.exists() {
                let _ = copy_dir_recursive_absent(&src, &dst);
            }
        }
    }
}

fn symlink_directories(original_cwd: &Path, worktree_path: &Path, entries: &[String]) {
    for rel_str in entries {
        let Some(rel) = validate_safe_relative(rel_str) else {
            continue;
        };
        let src = original_cwd.join(&rel);
        let dst = worktree_path.join(&rel);
        if !src.is_dir() || dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            continue;
        }
        #[cfg(windows)]
        let res = std::os::windows::fs::symlink_dir(&src, &dst);
        #[cfg(unix)]
        let res = std::os::unix::fs::symlink(&src, &dst);
        if res.is_err() {
            // Fixed-message warning only; never log absolute host paths or OS diagnostics.
            agent_telemetry::event!(
                Warn,
                "worktree symlink directory skipped due to platform error",
            );
            tracing::warn!(
                target: LOG_TARGET,
                "worktree symlink directory skipped due to platform error"
            );
        }
    }
}

fn copy_worktreeinclude(original_cwd: &Path, worktree_path: &Path) -> Result<(), WorktreeError> {
    let include_file = original_cwd.join(".worktreeinclude");
    if !include_file.is_file() {
        return Ok(());
    }
    let content =
        std::fs::read_to_string(&include_file).map_err(|e| WorktreeError::Io(e.to_string()))?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed.trim_end_matches('/');
        let Some(rel) = validate_safe_relative(cleaned) else {
            continue;
        };
        let src = original_cwd.join(&rel);
        let dst = worktree_path.join(&rel);
        if src.is_dir() {
            copy_dir_recursive_absent(&src, &dst).map_err(|e| WorktreeError::Io(e.to_string()))?;
        } else if src.is_file() && !dst.exists() {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| WorktreeError::Io(e.to_string()))?;
            }
            std::fs::copy(&src, &dst).map_err(|e| WorktreeError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

fn validate_safe_relative(raw: &str) -> Option<PathBuf> {
    let p = Path::new(raw);
    if p.is_absolute() || p.as_os_str().is_empty() {
        return None;
    }
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn copy_dir_recursive_absent(src: &Path, dst: &Path) -> std::io::Result<()> {
    if !dst.exists() {
        std::fs::create_dir_all(dst)?;
    }
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive_absent(&src_path, &dst_path)?;
        } else if ty.is_file() && !dst_path.exists() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}
