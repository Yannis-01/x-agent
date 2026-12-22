//! Conditional rule discovery for Claude-compatible `.claude/rules` directories.

use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
};

use context_management_contracts::memory::{MemoryFileInfo, MemoryLayer, MemoryType};

use crate::memory_rules::{
    frontmatter::{parse_frontmatter, processed_content},
    glob::match_glob,
};

fn normalize(path: &Path) -> PathBuf {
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
    output
}

fn path_key(path: &Path) -> String {
    let raw = normalize(path).to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

fn absolute_directory(directory: &str) -> PathBuf {
    let path = Path::new(directory);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    normalize(&absolute)
}

fn context_candidates(context_paths: &[String], base: &Path, directory: &str) -> Vec<String> {
    let root_key = path_key(base);
    let mut candidates = Vec::new();
    for raw in context_paths {
        if raw.trim().is_empty() {
            continue;
        }
        let raw_path = Path::new(raw);
        let normalized = if raw_path.is_absolute() {
            normalize(raw_path)
        } else {
            normalize(&absolute_directory(directory).join(raw_path))
        };
        let key = path_key(&normalized);
        if key.starts_with(&root_key) && key.as_bytes().get(root_key.len()) == Some(&b'/') {
            candidates.push(key[root_key.len() + 1_usize..].to_owned());
        }
        let text = raw.replace('\\', "/");
        let trimmed = text
            .strip_prefix("./")
            .unwrap_or(&text)
            .trim_matches('/')
            .to_owned();
        candidates.push(if cfg!(windows) {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed
        });
    }
    candidates
}

fn is_persistent(frontmatter: &crate::memory_rules::ParsedRuleFrontmatter) -> bool {
    frontmatter.effective_layer() == MemoryLayer::Persistent
}

fn matches_frontmatter(
    frontmatter: &crate::memory_rules::ParsedRuleFrontmatter,
    candidates: &[String],
) -> bool {
    frontmatter.globs.as_ref().is_some_and(|globs| {
        globs
            .iter()
            .any(|glob| candidates.iter().any(|path| match_glob(glob, path)))
    })
}

fn compat_rule_roots(project_root: &Path, user_home: Option<&Path>) -> Vec<(PathBuf, MemoryType)> {
    let mut roots = vec![(project_root.join(".claude/rules"), MemoryType::Project)];
    if let Some(home) = user_home {
        roots.push((home.join(".claude/rules"), MemoryType::User));
    }
    roots
}

fn scan_compat_dir(
    directory: &Path,
    memory_type: MemoryType,
    candidates: &[String],
    processed: &mut HashSet<String>,
    output: &mut Vec<MemoryFileInfo>,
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
        if !processed.insert(path_key(&path)) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(frontmatter) = parse_frontmatter(&raw) else {
            continue;
        };
        if is_persistent(&frontmatter) || !matches_frontmatter(&frontmatter, candidates) {
            continue;
        }
        output.push(MemoryFileInfo {
            path: path.to_string_lossy().into_owned(),
            r#type: memory_type,
            content: processed_content(&raw),
            parent: None,
            globs: frontmatter.globs,
            content_differs_from_disk: None,
            raw_content: None,
            mtime_ms: None,
            recall_count: None,
        });
    }
}

/// Match conditional rules from project and user `.claude/rules` directories.
pub fn match_compat_conditional_rules(
    project_root: &Path,
    user_home: Option<&Path>,
    directory: &str,
    context_paths: &[String],
) -> Vec<MemoryFileInfo> {
    let candidates = context_candidates(context_paths, project_root, directory);
    if candidates.is_empty() {
        return Vec::new();
    }
    let mut processed = HashSet::new();
    let mut output = Vec::new();
    for (root, memory_type) in compat_rule_roots(project_root, user_home) {
        scan_compat_dir(&root, memory_type, &candidates, &mut processed, &mut output);
    }
    output
}
