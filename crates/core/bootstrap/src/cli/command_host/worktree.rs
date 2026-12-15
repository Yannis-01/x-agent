//! Materialize an explicit checkout once, before starting or connecting to Core.
use super::BuiltinRuntime;
use codeagent_plugin_git::{GitPlugin, GitPluginConfig};
use git_contracts::{CreateWorktreeRequest, GitProvider, GitService};
use std::{ffi::OsString, io, path::PathBuf};

pub(super) fn normalize(mut args: Vec<OsString>) -> Vec<OsString> {
    // The command framework exposes long options for valued flags. Translate
    // the print-command alias only, leaving all literal terminal input alone.
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    if args[..end].iter().any(|arg| {
        arg.to_str()
            .is_some_and(|s| s.starts_with("-p") || s == "--print" || s.starts_with("--print="))
    }) {
        for arg in &mut args[..end] {
            if arg == "-w" {
                *arg = "--worktree".into();
            }
        }
    }
    args
}

pub(super) async fn create(source: PathBuf, name: String) -> io::Result<PathBuf> {
    git_contracts::validate_input_slug(&name).map_err(io::Error::other)?;
    if name.starts_with('-') || git_contracts::is_whitelisted_cleanup_slug(&name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid or reserved worktree name",
        ));
    }
    let mut runtime = BuiltinRuntime::new();
    let result = async {
        let git = runtime
            .mount_service::<_, GitService>(GitPlugin, GitPluginConfig::default())
            .await?;
        let created = git
            .create_worktree(CreateWorktreeRequest {
                repo_root: source,
                worktree_name: name.clone(),
                base_branch: None,
                sparse_paths: Vec::new(),
                retry_on_conflict: false,
            })
            .await
            .map_err(io::Error::other)?;
        let expected = git_contracts::worktree_path_for(&created.repo_root, &name)
            .map_err(io::Error::other)?;
        if created.worktree_path != expected || !expected.is_dir() {
            return Err(io::Error::other(
                "Git returned an unexpected worktree location",
            ));
        }
        Ok(expected)
    }
    .await;
    runtime.shutdown().await?;
    result
}
