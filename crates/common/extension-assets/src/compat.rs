//! Shared compatibility helpers for external asset conventions.
//!
//! This module deliberately contains format and path policy only. Catalogs remain
//! responsible for registering providers and applying Core source precedence.

use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use unicode_normalization::UnicodeNormalization;

/// A compatibility directory family controlled by one settings flag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompatKind {
    OpenCode,
    Claude,
    Agents,
}

/// Lock-free settings snapshot shared by synchronous filesystem providers.
#[derive(Debug, Default)]
pub struct CompatFlags {
    opencode: AtomicBool,
    claude: AtomicBool,
    agents: AtomicBool,
}

impl CompatFlags {
    /// Replace all flags from an effective settings object. Missing and invalid
    /// values are disabled.
    pub fn apply(&self, effective: &Value) {
        self.opencode.store(
            effective
                .get("opencodeCompat")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            Ordering::Relaxed,
        );
        self.claude.store(
            effective
                .get("claudeCompat")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            Ordering::Relaxed,
        );
        self.agents.store(
            effective
                .get("agentsCompat")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            Ordering::Relaxed,
        );
    }

    /// Whether this source may touch its compatibility directories.
    pub fn enabled(&self, kind: CompatKind) -> bool {
        match kind {
            CompatKind::OpenCode => self.opencode.load(Ordering::Relaxed),
            CompatKind::Claude => self.claude.load(Ordering::Relaxed),
            CompatKind::Agents => self.agents.load(Ordering::Relaxed),
        }
    }
}

/// Map an OpenCode tool spelling to the canonical Core tool name.
pub fn map_tool_name(name: &str) -> String {
    match name {
        "bash" => "Bash".to_owned(),
        "write" => "Write".to_owned(),
        "read" => "Read".to_owned(),
        "edit" => "Edit".to_owned(),
        "grep" => "Grep".to_owned(),
        "glob" => "Glob".to_owned(),
        "todowrite" => "TodoWrite".to_owned(),
        "question" => "AskUserQuestion".to_owned(),
        "task" => "Agent".to_owned(),
        "skill" => "Skill".to_owned(),
        "lsp" => "LSP".to_owned(),
        "websearch" => "WebSearch".to_owned(),
        "webfetch" => "WebFetch".to_owned(),
        "plan_exit" => "ExitPlanMode".to_owned(),
        "plan_enter" => "EnterPlanMode".to_owned(),
        other => other.to_owned(),
    }
}

/// Map legacy Claude/tool-runtime names to canonical Core names.
pub fn normalize_legacy_tool_name(name: &str) -> String {
    match name {
        "Task" => "Agent".to_owned(),
        "KillShell" => "TaskStop".to_owned(),
        "AgentOutputTool" | "BashOutputTool" => "TaskOutput".to_owned(),
        "dotfile" => "Dotfile".to_owned(),
        "external_directory_read" => "External_directory_read".to_owned(),
        "external_directory_write" => "External_directory_write".to_owned(),
        other => other.to_owned(),
    }
}

/// Normalize only the tool-name prefix of a permission rule such as
/// `Task(prompt:*)`, preserving its argument pattern verbatim.
pub fn normalize_legacy_tool_rule(rule: &str) -> String {
    map_tool_rule_with(rule, normalize_legacy_tool_name)
}

/// Map only the tool-name prefix of an OpenCode permission rule.
pub fn map_opencode_tool_rule(rule: &str) -> String {
    map_tool_rule_with(rule, map_tool_name)
}

fn map_tool_rule_with(rule: &str, mapper: impl FnOnce(&str) -> String) -> String {
    let split = rule.find('(').unwrap_or(rule.len());
    let (name, suffix) = rule.split_at(split);
    format!("{}{suffix}", mapper(name))
}

/// Compare permission names using the Core fallback rule.
pub fn tool_names_equal(left: &str, right: &str) -> bool {
    left == right
        || (!left.contains("__") && !right.contains("__") && left.eq_ignore_ascii_case(right))
}

/// Parse a string/array/object tool declaration into individual names.
///
/// Splitting is comma/whitespace aware outside parentheses, so `Bash(git log:*)`
/// remains one rule. An object uses truthy keys; an all-false object means `*`.
pub fn parse_tool_list(value: &Value) -> Vec<String> {
    let mut names = match value {
        Value::String(value) => split_tool_list(value),
        Value::Array(values) => values
            .iter()
            .filter_map(Value::as_str)
            .flat_map(split_tool_list)
            .collect(),
        Value::Object(values) => {
            let mut names: Vec<_> = values
                .iter()
                .filter(|(_, enabled)| !matches!(enabled, Value::Bool(false)))
                .map(|(name, _)| name.clone())
                .collect();
            if names.is_empty() {
                names.push("*".to_owned());
            }
            names
        }
        _ => Vec::new(),
    };
    if names.iter().any(|name| name == "*") {
        return vec!["*".to_owned()];
    }
    let mut seen = BTreeSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
}

/// Parse JSON with JavaScript-style line and block comments removed.
pub fn parse_jsonc(text: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(&strip_json_comments(text))
}

/// Remove comments without interpreting comment markers inside JSON strings.
pub fn strip_json_comments(text: &str) -> String {
    let mut output = String::new();
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(current) = chars.next() {
        if in_string {
            output.push(current);
            if escaped {
                escaped = false;
            } else if current == '\\' {
                escaped = true;
            } else if current == '"' {
                in_string = false;
            }
            continue;
        }
        if current == '"' {
            in_string = true;
            output.push(current);
        } else if current == '/' && chars.peek() == Some(&'/') {
            output.push(' ');
            chars.next();
            for character in chars.by_ref() {
                if character == '\n' {
                    output.push('\n');
                    break;
                }
            }
        } else if current == '/' && chars.peek() == Some(&'*') {
            output.push(' ');
            chars.next();
            while let Some(character) = chars.next() {
                if character == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
                if character == '\n' {
                    output.push('\n');
                }
            }
        } else {
            output.push(current);
        }
    }
    output
}

/// Convert OpenCode's one-based `$N` placeholders to Core's zero-based form.
pub fn convert_argument_indices(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::new();
    let mut copied_until = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'$' && bytes.get(index + 1).is_some_and(u8::is_ascii_digit) {
            let start = index + 1;
            let mut end = start;
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
            if bytes
                .get(end)
                .is_none_or(|character| !character.is_ascii_alphanumeric() && *character != b'_')
            {
                if let Ok(number) = text[start..end].parse::<usize>() {
                    output.push_str(&text[copied_until..index]);
                    output.push('$');
                    output.push_str(&number.saturating_sub(1).to_string());
                    copied_until = end;
                    index = end;
                    continue;
                }
            }
        }
        index += 1;
    }
    output.push_str(&text[copied_until..]);
    output
}

/// Infer the Core remote transport from an OpenCode URL.
pub fn infer_remote_type(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    let is_sse = lower.match_indices("/sse").any(|(index, _)| {
        matches!(
            lower.as_bytes().get(index + 4),
            None | Some(b'/' | b'?' | b'#')
        )
    });
    if is_sse {
        "sse"
    } else if lower.starts_with("ws://") || lower.starts_with("wss://") {
        "ws"
    } else {
        "http"
    }
}

/// OpenCode's semantic colors mapped to the Core palette.
pub fn map_color(color: &str) -> String {
    let lower = color.to_ascii_lowercase();
    match lower.as_str() {
        "primary" => "blue".to_owned(),
        "secondary" => "purple".to_owned(),
        "accent" | "info" => "cyan".to_owned(),
        "success" => "green".to_owned(),
        "warning" => "yellow".to_owned(),
        "error" => "red".to_owned(),
        "blue" | "purple" | "green" | "yellow" | "orange" | "pink" | "red" | "cyan" => lower,
        _ => nearest_palette_color(&lower).unwrap_or_else(|| "blue".to_owned()),
    }
}

fn nearest_palette_color(color: &str) -> Option<String> {
    let hex = color.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |range| u8::from_str_radix(&hex[range], 16).ok();
    let input = (channel(0..2)?, channel(2..4)?, channel(4..6)?);
    const PALETTE: [(&str, (u8, u8, u8)); 8] = [
        ("red", (239, 68, 68)),
        ("blue", (59, 130, 246)),
        ("green", (34, 197, 94)),
        ("yellow", (234, 179, 8)),
        ("purple", (168, 85, 247)),
        ("orange", (249, 115, 22)),
        ("pink", (236, 72, 153)),
        ("cyan", (6, 182, 212)),
    ];
    PALETTE
        .into_iter()
        .min_by_key(|(_, candidate)| squared_distance(input, *candidate))
        .map(|(name, _)| name.to_owned())
}

fn squared_distance(left: (u8, u8, u8), right: (u8, u8, u8)) -> u32 {
    let channels = [
        (i32::from(left.0), i32::from(right.0)),
        (i32::from(left.1), i32::from(right.1)),
        (i32::from(left.2), i32::from(right.2)),
    ];
    channels
        .into_iter()
        .map(|(left, right)| left.abs_diff(right).pow(2))
        .sum()
}

/// Map OpenCode model variants to Core effort values.
pub fn map_effort(variant: &str) -> Option<&'static str> {
    match variant.to_ascii_lowercase().as_str() {
        "low" | "minimal" | "none" => Some("low"),
        "medium" => Some("medium"),
        "high" | "thinking" => Some("high"),
        "max" => Some("max"),
        "xhigh" => Some("xhigh"),
        _ => None,
    }
}

/// Expand a leading `~` using the process user's home directory.
pub fn expand_tilde(path: &Path) -> PathBuf {
    if path == Path::new("~") {
        return home_dir();
    }
    path.strip_prefix("~/")
        .or_else(|_| path.strip_prefix("~\\"))
        .map(|rest| home_dir().join(rest))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Resolve an additional asset directory and suppress it when it aliases the
/// host-selected primary data directory.
pub fn distinct_additional_assets_dir(additional: &Path, primary: &Path) -> Option<PathBuf> {
    if additional.as_os_str().is_empty() {
        return None;
    }
    let additional = normalized_config_root(additional);
    (!same_path(&additional, &normalized_config_root(primary))).then_some(additional)
}

fn normalized_config_root(path: &Path) -> PathBuf {
    let path = expand_tilde(path);
    path.to_str()
        .map(|text| PathBuf::from(text.nfc().collect::<String>()))
        .unwrap_or(path)
}

/// Return plural-first OpenCode aliases for an asset kind.
pub fn opencode_subdirs(kind: &str) -> &'static [&'static str] {
    match kind {
        "skills" => &["skills", "skill"],
        "commands" => &["commands", "command"],
        "agents" => &["agents", "agent"],
        _ => &[],
    }
}

/// Return ancestor directories from nearest to farthest, bounded by a git root
/// and excluding the user's home directory itself.
pub fn upward_directories(cwd: &Path, project_root: Option<&Path>) -> Vec<PathBuf> {
    let cwd = normalize_path(cwd);
    let home = home_dir();
    let git_root = effective_git_root(&cwd, project_root);
    let mut current = cwd;
    let mut result = Vec::new();
    loop {
        if same_path(&current, &home) {
            break;
        }
        result.push(current.clone());
        if git_root
            .as_ref()
            .is_some_and(|root| same_path(&current, root))
        {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if same_path(parent, &current) {
            break;
        }
        current = parent.to_path_buf();
    }
    result
}

/// Resolve the repository's main checkout, or the directory itself outside Git.
pub fn canonical_git_root_or_self(directory: &Path) -> PathBuf {
    let directory = normalize_path(directory);
    find_git_root(&directory).map_or(directory, |root| main_worktree_root(&root))
}

/// Discover native project asset directories nearest first. A linked worktree
/// inherits the main checkout's asset directory only when its own root lacks it.
pub fn discover_native_project_dirs(
    cwd: &Path,
    project_root: Option<&Path>,
    kind: &str,
) -> Vec<PathBuf> {
    // Keep observable paths stable for callers using a Windows 8.3 name or a
    // symlink, without letting the alias change the canonical scan boundary.
    let lexical = std::path::absolute(cwd).ok();
    let mut aliases = lexical.as_deref().into_iter().flat_map(Path::ancestors);
    let mut paths: Vec<_> = upward_directories(cwd, project_root)
        .into_iter()
        .map(|directory| {
            aliases
                .next()
                .filter(|alias| same_path(alias, &directory))
                .unwrap_or(&directory)
                .join(".cac")
                .join(kind)
        })
        .filter(|path| path.is_dir())
        .collect();
    if let Some(root) = find_git_root(cwd) {
        let main = main_worktree_root(&root);
        let fallback = main.join(".cac").join(kind);
        if !same_path(&main, &root)
            && !root.join(".cac").join(kind).is_dir()
            && !same_path(&main, &home_dir())
            && fallback.is_dir()
            && !paths.iter().any(|path| same_path(path, &fallback))
        {
            paths.push(fallback);
        }
    }
    paths
}

fn main_worktree_root(worktree: &Path) -> PathBuf {
    let linked_root = (|| {
        let git_file = worktree.join(".git");
        if !fs::symlink_metadata(&git_file).ok()?.is_file() {
            return None;
        }
        let marker = crate::read_text_file(&git_file, 4096).ok()?;
        let git_dir = normalize_path(&worktree.join(marker.trim().strip_prefix("gitdir:")?.trim()));
        let common_dir = crate::read_text_file(&git_dir.join("commondir"), 4096).ok()?;
        let common = normalize_path(&git_dir.join(common_dir.trim()));
        // The local marker alone must not redirect `.mcp.json` mutations into
        // another checkout. A linked worktree has a registration *and* a
        // backlink to this specific marker in the common Git directory.
        let registrations = common.join("worktrees");
        if common.file_name()? != ".git"
            || !fs::symlink_metadata(&registrations).ok()?.is_dir()
            || !same_path(git_dir.parent()?, &registrations)
        {
            return None;
        }
        let backlink = crate::read_text_file(&git_dir.join("gitdir"), 4096).ok()?;
        if !same_path(&git_dir.join(backlink.trim()), &git_file) {
            return None;
        }
        common.parent().map(Path::to_path_buf)
    })();
    linked_root.unwrap_or_else(|| worktree.to_path_buf())
}

/// Find enabled compatibility child directories in nearest-first order.
pub fn discover_compat_dirs(
    cwd: &Path,
    project_root: Option<&Path>,
    config_dir: &str,
    kind: &str,
) -> Vec<PathBuf> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    let aliases = (config_dir == ".opencode")
        .then(|| opencode_subdirs(kind))
        .unwrap_or(&[]);
    for directory in upward_directories(cwd, project_root) {
        for child in aliases.iter().copied().chain([kind]) {
            let path = directory.join(config_dir).join(child);
            if path.is_dir() {
                let key = path_key(&path);
                if seen.insert(key) {
                    result.push(path);
                }
            }
        }
    }
    result
}

/// Discover user-level compatibility child directories in source order.
pub fn discover_user_compat_dirs(
    kind: CompatKind,
    asset: &str,
    opencode_config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let (roots, aliases): (Vec<PathBuf>, &[&str]) = match kind {
        CompatKind::OpenCode => (
            opencode_config_dir.map_or_else(
                || {
                    vec![
                        home_dir().join(".config/opencode"),
                        home_dir().join(".opencode"),
                    ]
                },
                |directory| vec![expand_tilde(directory)],
            ),
            opencode_subdirs(asset),
        ),
        CompatKind::Claude => (vec![home_dir().join(".claude")], &[]),
        CompatKind::Agents => (vec![home_dir().join(".agents")], &[]),
    };
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for root in roots {
        for child in aliases.iter().copied().chain([asset]) {
            let path = root.join(child);
            if path.is_dir() && seen.insert(path_key(&path)) {
                result.push(path);
            }
        }
    }
    result
}

/// Discover OpenCode JSON/JSONC files in project-first precedence order.
///
/// The boolean marks user-level candidates. `OPENCODE_CONFIG_DIR` replaces the
/// two default user directories when it is set.
pub fn discover_opencode_config_files(
    cwd: &Path,
    project_root: Option<&Path>,
    opencode_config_dir: Option<&Path>,
) -> Vec<(PathBuf, bool)> {
    const NAMES: [&str; 3] = ["opencode.json", "opencode.jsonc", "config.json"];
    let mut candidates = Vec::new();
    for directory in upward_directories(cwd, project_root) {
        for base in [directory.clone(), directory.join(".opencode")] {
            candidates.extend(NAMES.into_iter().map(|name| (base.join(name), false)));
        }
    }
    let user_roots = opencode_config_dir.map_or_else(
        || {
            vec![
                home_dir().join(".config/opencode"),
                home_dir().join(".opencode"),
            ]
        },
        |directory| vec![expand_tilde(directory)],
    );
    for base in user_roots {
        candidates.extend(NAMES.into_iter().map(|name| (base.join(name), true)));
    }

    let mut seen = BTreeSet::new();
    candidates
        .into_iter()
        .filter(|(path, _)| path.is_file())
        .filter(|(path, _)| seen.insert(path_key(path)))
        .collect()
}

/// Compare paths after canonicalization and Windows normalization.
pub fn same_path(left: &Path, right: &Path) -> bool {
    path_key(left) == path_key(right)
}

fn normalize_path(path: &Path) -> PathBuf {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if cfg!(windows)
        && let Some(text) = canonical.to_str()
    {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(disk) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(disk);
        }
    }
    canonical
}

fn path_key(path: &Path) -> std::ffi::OsString {
    let mut key = normalize_path(path).into_os_string();
    if cfg!(windows) {
        key.make_ascii_lowercase();
    }
    key
}

fn effective_git_root(cwd: &Path, project_root: Option<&Path>) -> Option<PathBuf> {
    let cwd_root = find_git_root(cwd)?;
    let session_root = project_root.and_then(find_git_root);
    match session_root {
        Some(session)
            if !same_path(&main_worktree_root(&cwd_root), &session)
                && cwd_root
                    .ancestors()
                    .skip(1)
                    .any(|path| same_path(path, &session)) =>
        {
            Some(session)
        }
        _ => Some(cwd_root),
    }
}

fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut current = normalize_path(start);
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        let parent = current.parent()?.to_path_buf();
        if parent == current {
            return None;
        }
        current = parent;
    }
}

fn home_dir() -> PathBuf {
    env::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn split_tool_list(value: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for character in value.chars() {
        match character {
            '(' => {
                depth += 1;
                current.push(character);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(character);
            }
            ',' => {
                if depth == 0 {
                    if !current.trim().is_empty() {
                        result.push(current.trim().to_owned());
                        current.clear();
                    }
                } else {
                    current.push(character);
                }
            }
            character if character.is_whitespace() => {
                if depth == 0 {
                    if !current.trim().is_empty() {
                        result.push(current.trim().to_owned());
                        current.clear();
                    }
                } else {
                    current.push(character);
                }
            }
            _ => current.push(character),
        }
    }
    if !current.trim().is_empty() {
        result.push(current.trim().to_owned());
    }
    result
}

/// Read a record from a parsed JSON object without repeating object checks.
pub fn object_record(value: &Value, key: &str) -> Map<String, Value> {
    value
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "../tests/unit/compat/tests.rs"]
mod tests;
