//! `.cac-plugin/plugin.json` 的解析、校验和组件发现。
//!
//! 清单的写法由 `plugin-management-contracts` 里的类型描述；这里检查名称、版本
//! 和路径是否符合规则，并在插件目录里找出实际存在的组件。

use codeagent_extension_assets::{display_path, validate_command_name};
use plugin_management_contracts::{
    CommandEntry, CommandsDeclaration, McpServersDeclaration, PathList, PluginComponents,
    PluginError, PluginManifest,
};
use std::path::{Component, Path, PathBuf};
use subagent_management_contracts::{AgentSource, parse_agent_definition};

/// 清单的文件名。
pub const PLUGIN_MANIFEST: &str = "plugin.json";
/// 清单文件允许的最大字节数。
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// 在插件目录里向下查找组件时允许的最大层数。
const MAX_SCAN_DEPTH: usize = 8;
/// 默认的组件位置，清单没有另行声明时使用。
const DEFAULT_SKILLS: &[&str] = &["skills"];
const DEFAULT_COMMANDS: &[&str] = &["commands"];
const DEFAULT_AGENTS: &[&str] = &["agents"];
const DEFAULT_HOOKS: &[&str] = &["hooks/hooks.json"];
const DEFAULT_OUTPUT_STYLES: &[&str] = &["output-styles"];
const DEFAULT_WORKFLOWS: &[&str] = &["workflows"];

/// 名称的规则：1 到 64 个字符，可以使用字母、数字、`-` 和 `_`，并以字母或数字
/// 开头。插件和市场的名称都用这条规则。
///
/// 名称会成为它提供的技能和命令的名称的一部分，而技能和命令的名称不允许带
/// 句点，所以这里比界面输入框接受的字符略少。
pub fn validate_name(name: &str) -> Result<(), String> {
    let is_allowed =
        |character: char| character.is_ascii_alphanumeric() || character == '-' || character == '_';
    if name.is_empty()
        || name.len() > 64
        || !name.starts_with(|character: char| character.is_ascii_alphanumeric())
        || !name.chars().all(is_allowed)
    {
        return Err(format!(
            "\"{name}\" must be 1 to 64 characters made of letters, digits, \"-\" or \"_\", \
and start with a letter or a digit"
        ));
    }
    Ok(())
}

/// 校验版本并把它补全为语义化版本。`1` 和 `1.2` 分别补全为 `1.0.0` 和 `1.2.0`。
pub fn normalize_version(version: &str) -> Result<String, String> {
    let trimmed = version.trim();
    if let Ok(parsed) = semver::Version::parse(trimmed) {
        return Ok(parsed.to_string());
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    let is_short_numeric = parts.len() < 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    if is_short_numeric {
        let number = |index: usize| parts.get(index).copied().unwrap_or("0");
        return Ok(format!("{}.{}.{}", number(0), number(1), number(2)));
    }
    Err(format!("\"{version}\" is not a semantic version"))
}

/// 清单里声明的位置必须是插件目录内的相对路径。开头的 `./` 是允许的。
fn inner_path(field: &str, value: &str) -> Result<PathBuf, PluginError> {
    let trimmed = value.trim();
    let path = Path::new(trimmed);
    let is_inner = !trimmed.is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    if is_inner {
        Ok(super::config::lexical_path(path))
    } else {
        Err(PluginError::Invalid(
            field.to_owned(),
            "must be a relative path inside the plugin directory".to_owned(),
        ))
    }
}

fn check_path_list(field: &str, list: &PathList) -> Result<(), PluginError> {
    for path in list.paths() {
        inner_path(field, path)?;
    }
    Ok(())
}

/// 解析并校验一份 `plugin.json`。`text` 是文件的内容。
pub fn parse_plugin_manifest(text: &str) -> Result<PluginManifest, PluginError> {
    let invalid = |reason: String| PluginError::Invalid(PLUGIN_MANIFEST.to_owned(), reason);
    let mut manifest: PluginManifest =
        serde_json::from_str(text).map_err(|error| invalid(format!("is not valid: {error}")))?;

    validate_name(&manifest.name).map_err(invalid)?;
    if let Some(version) = &manifest.version {
        manifest.version = Some(normalize_version(version).map_err(invalid)?);
    }
    for dependency in &manifest.dependencies {
        validate_name(dependency.name()).map_err(invalid)?;
        if let Some(marketplace) = dependency.marketplace() {
            validate_name(marketplace).map_err(invalid)?;
        }
    }
    for (field, list) in [
        ("skills", &manifest.skills),
        ("agents", &manifest.agents),
        ("hooks", &manifest.hooks),
        ("workflows", &manifest.workflows),
        ("outputStyles", &manifest.output_styles),
    ] {
        if let Some(list) = list {
            check_path_list(field, list)?;
        }
    }
    match &manifest.commands {
        Some(CommandsDeclaration::Path(path)) => {
            inner_path("commands", path)?;
        }
        Some(CommandsDeclaration::Paths(paths)) => {
            for path in paths {
                inner_path("commands", path)?;
            }
        }
        Some(CommandsDeclaration::Entries(entries)) => {
            for (name, entry) in entries {
                validate_command_name(name)
                    .map_err(|_| invalid(format!("command \"{name}\" has an invalid name")))?;
                if let CommandEntry::Declared {
                    source: Some(source),
                    ..
                } = entry
                {
                    inner_path("commands", source)?;
                }
                if matches!(
                    entry,
                    CommandEntry::Declared {
                        source: None,
                        content: None,
                        ..
                    }
                ) {
                    return Err(invalid(format!(
                        "command \"{name}\" declares neither a source nor content"
                    )));
                }
            }
        }
        None => (),
    }
    match &manifest.mcp_servers {
        Some(McpServersDeclaration::File(path)) => {
            inner_path("mcpServers", path)?;
        }
        Some(McpServersDeclaration::Files(paths)) => {
            for path in paths {
                inner_path("mcpServers", path)?;
            }
        }
        Some(McpServersDeclaration::Inline(_)) | None => (),
    }
    Ok(manifest)
}

/// 读取并解析插件目录里的清单。
pub fn read_plugin_manifest(root: &Path) -> Result<PluginManifest, PluginError> {
    let path = root.join(super::config::MANIFEST_DIR).join(PLUGIN_MANIFEST);
    let missing = || {
        PluginError::Invalid(
            PLUGIN_MANIFEST.to_owned(),
            format!(
                "the plugin has no {}/{}",
                super::config::MANIFEST_DIR,
                PLUGIN_MANIFEST
            ),
        )
    };
    let metadata = std::fs::metadata(&path).map_err(|_| missing())?;
    if !metadata.is_file() {
        return Err(missing());
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(PluginError::Invalid(
            PLUGIN_MANIFEST.to_owned(),
            "the manifest is too large".to_owned(),
        ));
    }
    let text = std::fs::read_to_string(&path).map_err(|error| {
        PluginError::Invalid(
            PLUGIN_MANIFEST.to_owned(),
            format!("the manifest cannot be read: {}", error.kind()),
        )
    })?;
    parse_plugin_manifest(&text)
}

/// 组件的位置，以及它是否由清单声明；没有声明时使用默认位置。
fn locations(declared: Option<&PathList>, defaults: &[&str]) -> (Vec<PathBuf>, bool) {
    declared.map_or_else(
        || (defaults.iter().map(PathBuf::from).collect(), false),
        |list| (list.paths().iter().map(PathBuf::from).collect(), true),
    )
}

/// 一个位置在插件目录里的路径。位置不存在时返回 `None`；只有清单明确声明的
/// 位置不存在才算问题，默认位置不存在只表示插件没有这类组件。
fn existing(
    root: &Path,
    location: &Path,
    declared: bool,
    label: &str,
    issues: &mut Vec<String>,
) -> Option<PathBuf> {
    let path = root.join(location);
    if path.exists() {
        return Some(path);
    }
    if declared {
        issues.push(format!(
            "{label} location {} does not exist",
            location.display()
        ));
    }
    None
}

/// 一类组件在各个位置上的名称。
fn names_at(
    root: &Path,
    declared: Option<&PathList>,
    defaults: &[&str],
    label: &str,
    issues: &mut Vec<String>,
    names: impl Fn(&Path) -> Vec<String>,
) -> Vec<String> {
    let (locations, is_declared) = locations(declared, defaults);
    locations
        .iter()
        .filter_map(|location| existing(root, location, is_declared, label, issues))
        .flat_map(|path| names(&path))
        .collect()
}

fn file_stem(path: &Path) -> Vec<String> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| vec![stem.to_owned()])
        .unwrap_or_default()
}

fn names_in(directory: &Path, extension: &str, recursive: bool, depth: usize) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    let mut names = Vec::new();
    for path in paths {
        let Ok(kind) = path.symlink_metadata() else {
            continue;
        };
        if kind.file_type().is_dir() {
            if recursive && depth < MAX_SCAN_DEPTH {
                names.extend(names_in(&path, extension, recursive, depth + 1));
            }
        } else if path.extension().is_some_and(|value| value == extension)
            && path.is_file()
            && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
        {
            names.push(stem.to_owned());
        }
    }
    names
}

/// 一个位置上的技能名称，与技能目录登记这些技能时使用的名称相同：顶层的
/// 技能取文件头里的 `name`，没有写时取目录名或文件名；嵌套子目录里的技能
/// 取各级目录名，用冒号连接。
fn skill_names(location: &Path) -> Vec<String> {
    codeagent_extension_assets::scan_skills(
        location,
        codeagent_extension_assets::DEFAULT_MAX_FILE_BYTES,
    )
    .into_iter()
    .map(|skill| skill.name)
    .collect()
}

/// 列出 `location` 里及其子目录中的子代理定义文件，以及每个文件相对 `location`
/// 的目录 namespace。符号链接既不当作文件读取，也不跟随进入其他目录。
pub(crate) fn agent_files(location: &Path) -> Vec<(PathBuf, Vec<String>)> {
    let mut files = Vec::new();
    if location.is_file() {
        files.push((location.to_path_buf(), Vec::new()));
        return files;
    }
    collect_agent_files(location, MAX_SCAN_DEPTH, &mut Vec::new(), &mut files);
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

fn collect_agent_files(
    directory: &Path,
    depth: usize,
    namespace: &mut Vec<String>,
    files: &mut Vec<(PathBuf, Vec<String>)>,
) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_file() {
            if path.extension().is_some_and(|extension| extension == "md") {
                files.push((path, namespace.clone()));
            }
        } else if meta.file_type().is_dir() && depth > 0 {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            namespace.push(name.to_owned());
            collect_agent_files(&path, depth - 1, namespace, files);
            namespace.pop();
        }
    }
}

/// 一个位置上的子代理名称。名称由目录 namespace 和文件头里的 `name` 组成；
/// 文件没有声明名称时取文件名。
fn agent_names(location: &Path) -> Vec<String> {
    agent_files(location)
        .into_iter()
        .filter_map(|(file, namespace)| {
            let frontmatter = codeagent_extension_assets::read_frontmatter_file(
                &file,
                codeagent_extension_assets::DEFAULT_MAX_FILE_BYTES,
            )
            .ok()?;
            let label = file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("unnamed");
            let definition = parse_agent_definition(
                &frontmatter,
                AgentSource::Plugin,
                &display_path(&file),
                label,
            )
            .ok()??;
            let mut parts = namespace;
            parts.push(definition.name);
            Some(parts.join(":"))
        })
        .collect()
}

/// 一个位置上的命令名称，与命令目录登记这些命令时使用的名称相同：文件相对
/// 于这个位置的各级目录名和去掉 `.md` 的文件名，用冒号连接。
fn command_names(location: &Path) -> Vec<String> {
    if location.is_file() {
        return location
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| vec![stem.to_owned()])
            .unwrap_or_default();
    }
    codeagent_extension_assets::scan_commands(
        location,
        codeagent_extension_assets::DEFAULT_MAX_FILE_BYTES,
    )
    .into_iter()
    .map(|command| command.name)
    .collect()
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names.dedup();
    names
}

/// 在插件目录里找出实际存在的组件。第二项是清单声明了、却没有找到的位置。
pub fn discover_components(
    root: &Path,
    manifest: &PluginManifest,
) -> (PluginComponents, Vec<String>) {
    let mut issues = Vec::new();

    let skills = names_at(
        root,
        manifest.skills.as_ref(),
        DEFAULT_SKILLS,
        "skills",
        &mut issues,
        skill_names,
    );
    let (command_locations, commands_declared) = match &manifest.commands {
        Some(CommandsDeclaration::Path(path)) => (vec![PathBuf::from(path)], true),
        Some(CommandsDeclaration::Paths(paths)) => {
            (paths.iter().map(PathBuf::from).collect(), true)
        }
        // 以名称声明的命令加在 `commands/` 目录里发现的命令之上，不取代它。
        Some(CommandsDeclaration::Entries(_)) => {
            (DEFAULT_COMMANDS.iter().map(PathBuf::from).collect(), false)
        }
        None => (DEFAULT_COMMANDS.iter().map(PathBuf::from).collect(), false),
    };
    let mut commands = Vec::new();
    if let Some(CommandsDeclaration::Entries(entries)) = &manifest.commands {
        for (name, entry) in entries {
            if let CommandEntry::Declared {
                source: Some(source),
                ..
            } = entry
            {
                existing(root, Path::new(source), true, "commands", &mut issues);
            }
            commands.push(name.clone());
        }
    }
    for location in &command_locations {
        if let Some(path) = existing(root, location, commands_declared, "commands", &mut issues) {
            commands.extend(command_names(&path));
        }
    }
    let agents = names_at(
        root,
        manifest.agents.as_ref(),
        DEFAULT_AGENTS,
        "agents",
        &mut issues,
        agent_names,
    );
    let hooks = names_at(
        root,
        manifest.hooks.as_ref(),
        DEFAULT_HOOKS,
        "hooks",
        &mut issues,
        |path| {
            if path.is_file() {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| vec![name.to_owned()])
                    .unwrap_or_default()
            } else {
                names_in(path, "json", false, 0)
            }
        },
    );
    let output_styles = names_at(
        root,
        manifest.output_styles.as_ref(),
        DEFAULT_OUTPUT_STYLES,
        "outputStyles",
        &mut issues,
        |path| {
            if path.is_file() {
                file_stem(path)
            } else {
                names_in(path, "md", false, 0)
            }
        },
    );
    let workflows = names_at(
        root,
        manifest.workflows.as_ref(),
        DEFAULT_WORKFLOWS,
        "workflows",
        &mut issues,
        |path| {
            if path.is_file() {
                file_stem(path)
            } else {
                names_in(path, "js", true, 0)
            }
        },
    );

    // MCP 服务器不在这里发现：它们的配置要经过检查，名称还要带上插件的
    // 前缀，见 `mcp` 模块和 `catalog` 的 `load_installed`。
    (
        PluginComponents {
            skills: sorted(skills),
            hooks: sorted(hooks),
            mcp_servers: Vec::new(),
            commands: sorted(commands),
            agents: sorted(agents),
            output_styles: sorted(output_styles),
            workflows: sorted(workflows),
        },
        issues,
    )
}

#[cfg(test)]
#[path = "../tests/unit/manifest/tests.rs"]
mod tests;
