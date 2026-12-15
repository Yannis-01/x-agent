//! ToolBeforeEvent path-escape guard (`UC-GIT-26`) for active worktree sessions.

use super::session_worktree::SessionWorktreeManager;
use std::path::{Component, Path, PathBuf};
use tool_execution_contracts::{PreToolDecision, ToolBeforeRequest};

pub fn evaluate_tool_before(
    manager: &SessionWorktreeManager,
    request: &ToolBeforeRequest,
) -> PreToolDecision {
    let input = request.input();
    let caller_sid = input.caller().session_id();
    let session_id = if !caller_sid.as_str().is_empty() {
        caller_sid
    } else if let Some(origin_sid) = input.origin().session_id() {
        origin_sid
    } else {
        return PreToolDecision::Allow;
    };
    let Some(active) = manager.active_snapshot(session_id) else {
        return PreToolDecision::Allow;
    };

    let wt_root = canonicalize_best_effort(&active.worktree_path);
    let orig_root = canonicalize_best_effort(&active.original_cwd);
    let inferred_repo_root = infer_repo_root_from_worktree(&wt_root);
    let args = input.effective_arguments();
    let tool_name = input.call().name.as_str();

    // Shell tools: block explicit references into `original_cwd` or repo root outside `worktree_path`.
    if matches!(tool_name, "Bash" | "PowerShell")
        && let Some(cmd) = args.get("command").and_then(serde_json::Value::as_str)
    {
        if shell_command_escapes_worktree(cmd, &wt_root, &orig_root, inferred_repo_root.as_deref())
        {
            return PreToolDecision::Deny {
                code: None,
                reason: "shell command targets parent workspace outside active worktree".into(),
            };
        }
    }

    // Inspect path-bearing arguments across file and search tools.
    for key in ["file_path", "path", "directory", "cwd", "target_path"] {
        if let Some(raw) = args.get(key).and_then(serde_json::Value::as_str) {
            if raw.trim().is_empty() {
                continue;
            }
            if path_escapes_worktree(raw, &wt_root, &orig_root) {
                return PreToolDecision::Deny {
                    code: None,
                    reason: format!(
                        "tool argument '{key}' targets path outside active session worktree"
                    ),
                };
            }
        }
    }

    PreToolDecision::Allow
}

fn path_escapes_worktree(raw: &str, wt_root: &Path, orig_root: &Path) -> bool {
    let p = Path::new(raw);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        wt_root.join(p)
    };
    let resolved = canonicalize_deepest_existing(&candidate);
    if is_within(&resolved, wt_root) {
        return false;
    }
    // Any resolved path escaping the active worktree (including back to `original_cwd`) is blocked.
    is_within(&resolved, orig_root) || !p.is_absolute() || candidate != wt_root
}

fn infer_repo_root_from_worktree(wt_root: &Path) -> Option<PathBuf> {
    let mut cur = wt_root.parent()?;
    while let Some(name) = cur.file_name().and_then(|s| s.to_str()) {
        if name == "worktrees"
            && let Some(parent) = cur.parent()
            && parent.file_name().and_then(|s| s.to_str()) == Some(".codeagent")
        {
            return parent.parent().map(Path::to_path_buf);
        }
        cur = cur.parent()?;
    }
    None
}

fn shell_command_escapes_worktree(
    cmd: &str,
    wt_root: &Path,
    orig_root: &Path,
    repo_root: Option<&Path>,
) -> bool {
    let orig_str = orig_root.to_string_lossy();
    let wt_str = wt_root.to_string_lossy();
    let repo_str = repo_root.map(|p| p.to_string_lossy());
    for token in cmd.split_whitespace() {
        let trimmed = token.trim_matches(|c| matches!(c, '"' | '\'' | ';' | '&' | '|'));
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            let resolved = canonicalize_deepest_existing(p);
            if !is_within(&resolved, wt_root)
                && (is_within(&resolved, orig_root)
                    || repo_root.is_some_and(|r| is_within(&resolved, r)))
            {
                return true;
            }
        }
        if !wt_str.is_empty() && !trimmed.starts_with(wt_str.as_ref()) {
            if !orig_str.is_empty() && trimmed.starts_with(orig_str.as_ref()) {
                return true;
            }
            if let Some(ref rs) = repo_str
                && !rs.is_empty()
                && trimmed.starts_with(rs.as_ref())
            {
                return true;
            }
        }
    }
    false
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    strip_verbatim(std::fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path)))
}

fn canonicalize_deepest_existing(path: &Path) -> PathBuf {
    let norm = lexical_normalize(path);
    let mut base = norm.clone();
    let mut tail = Vec::new();
    while !base.exists() {
        let Some(name) = base.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        if !base.pop() {
            break;
        }
    }
    let mut resolved = strip_verbatim(std::fs::canonicalize(&base).unwrap_or(base));
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    strip_verbatim(out)
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn is_within(target: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut t = target.components();
        root.components().all(|w| {
            t.next().is_some_and(|g| {
                g.as_os_str()
                    .to_str()
                    .zip(w.as_os_str().to_str())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            })
        })
    }
    #[cfg(not(windows))]
    {
        target.starts_with(root)
    }
}
