//! 从目录中发现并加载技能文件和命令文件。
//!
//! 技能目录和命令目录（都由技能插件内置的文件系统来源提供）扫描的都是同一种
//! 磁盘布局，把插件携带的技能和命令登记到目录的来源也可以直接使用这里的扫描。加载结果只包含文件
//! 本身决定的内容：来源的层级（它来自哪个目录、同名时谁优先）和可见性状态由
//! 登记它的目录决定，不在这里出现。
//!
//! 读不出来、缺少文件头、名称不合法或正文为空的文件被跳过，并记一条警告日志。
//! 日志只带条目名、名称和原因，不包含文件的绝对路径和内容。

use crate::{
    AssetError, CommandFields, Frontmatter, SkillFields, display_path, parse_command_fields,
    parse_frontmatter, parse_skill_fields, placeholder_hints, read_frontmatter_file,
    read_text_file, validate_command_name, validate_skill_name,
};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

/// 技能目录向下的最大层数，根目录是第 0 层。`a/b/SKILL.md` 的名称是 `a:b`。
const MAX_NAMESPACE_DEPTH: usize = 4;

/// 命令目录向下的最大层数，根目录是第 0 层。
const MAX_COMMAND_DEPTH: usize = 8;

/// 没有声明 `description` 时，说明取正文的第一行，至多保留这么多个字符。
const MAX_DESCRIPTION_CHARS: usize = 500;

/// 一份技能文件解析后的内容。不包含来源层级和可见性状态，这两项由登记它的
/// 目录决定。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadedSkill {
    /// 技能的名称。顶层的技能取文件头中的 `name`，没有写时取文件名或目录名；
    /// 位于嵌套子目录中的技能取各级目录名，用 `:` 连接，例如 `docs:api`。
    pub name: String,
    /// 用途说明：文件头中的 `description`，没有写时取正文的第一行。
    pub description: String,
    /// 文件头中的 `when-to-use`（也接受 `when_to_use`）。
    pub when_to_use: Option<String>,
    /// 文件头中的 `version`。
    pub version: Option<String>,
    /// 给人看的文件位置，目录分隔符已统一成正斜杠。
    pub path: String,
    /// 正文的原文。
    pub content: String,
    /// 技能文件所在目录的真实路径。目录形式是 `<name>`，单文件形式是文件所在的目录。
    pub directory: PathBuf,
    /// 是否为目录形式（`<name>/SKILL.md`）。
    pub is_bundle: bool,
    /// 文件在磁盘上的原生路径，供删除等文件操作使用。
    ///
    /// `path` 是展示字符串，目录分隔符已被统一成正斜杠；在 Unix 上反斜杠可以
    /// 是文件名的一部分，所以不能拿 `path` 当文件路径用。
    pub native_path: PathBuf,
    /// 文件头中的调用策略字段。
    pub fields: SkillFields,
}

/// 一份命令文件解析后的内容。与 [`LoadedSkill`] 一样，不包含来源层级，它由
/// 登记这个命令的目录决定。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadedCommand {
    /// 命令的名称：文件相对于扫描目录的各级目录名和去掉 `.md` 的文件名，用
    /// `:` 连接，例如 `team/fix.md` 是 `team:fix`。文件头中的 `name` 只用于
    /// 显示，不影响它。
    pub name: String,
    /// 用途说明：文件头中的 `description`，没有写时取正文的第一行。
    pub description: String,
    /// 给人看的文件位置，目录分隔符已统一成正斜杠。
    pub path: String,
    /// 正文的原文。
    pub content: String,
    /// 命令文件所在目录的真实路径。
    pub directory: PathBuf,
    /// 文件在磁盘上的原生路径，供删除等文件操作使用；不能拿 `path` 当文件
    /// 路径用。
    pub native_path: PathBuf,
    /// 文件头中的调用策略字段。其中自动补全的参数提示已经按正文里的占位符
    /// 推导过。
    pub fields: CommandFields,
}

/// 扫描一个技能目录，返回其中全部可用的技能。
///
/// 直接含有 `SKILL.md` 的子目录是一个目录形式的技能；不含有 `SKILL.md` 的
/// 子目录是命名空间，继续向下一层寻找（命名空间目录至多向下 4 层），目录的
/// 层级用 `:` 连接成为技能的名称。目录里的 `.md` 文件是单文件形式的技能。
/// 结果按路径排序。
///
/// 目录不存在或读不出来时返回空列表。读不出来、超过 `max_file_bytes`、缺少
/// 文件头、名称不合法或正文为空的文件被跳过。
pub fn scan_skills(root: &Path, max_file_bytes: usize) -> Vec<LoadedSkill> {
    let mut skills = Vec::new();
    walk_skills(root, "", 0, max_file_bytes, &mut skills);
    skills
}

/// 扫描一个目录。直接含有 `SKILL.md` 的子目录是一个目录形式的技能；不含有
/// `SKILL.md` 的子目录可能是命名空间，继续向下一层寻找，目录的层级用 `:`
/// 连接成为技能的名称。
fn walk_skills(
    directory: &Path,
    namespace: &str,
    depth: usize,
    max_file_bytes: usize,
    skills: &mut Vec<LoadedSkill>,
) {
    if depth > MAX_NAMESPACE_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                // 不记录完整路径：它包含用户主目录或项目位置。条目名足以定位
                // 是哪一项出了问题。
                tracing::warn!(
                    entry = ?path.file_name().and_then(|name| name.to_str()),
                    error = %error,
                    "skill entry skipped"
                );
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        // 形态在这里由文件系统判定（目录还是普通文件），并显式传给加载器。
        // 下游一律使用这个判定，不再从文件名推断：根目录下直接放置的
        // `SKILL.md` 是单文件技能，按文件名推断会把它当成目录形式的技能。
        if metadata.is_dir() {
            let file = path.join("SKILL.md");
            let Some(segment) = directory_name(&path) else {
                continue;
            };
            let name = if namespace.is_empty() {
                segment.clone()
            } else {
                format!("{namespace}:{segment}")
            };
            if file.is_file() {
                match load_skill(&file, &path, &name, true, max_file_bytes) {
                    Ok(skill) => skills.push(skill),
                    Err(error) => report_skipped(&file, &name, error),
                }
                continue;
            }
            // 目录下没有技能主文件：把它当作命名空间，向下一层寻找。
            walk_skills(&path, &name, depth + 1, max_file_bytes, skills);
            continue;
        }
        let is_markdown = path.extension().is_some_and(|extension| extension == "md");
        if !metadata.is_file() || !is_markdown {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let name = if namespace.is_empty() {
            stem.to_owned()
        } else {
            format!("{namespace}:{stem}")
        };
        match load_skill(&path, directory, &name, false, max_file_bytes) {
            Ok(skill) => skills.push(skill),
            Err(error) => report_skipped(&path, &name, error),
        }
    }
}

/// 目录名的字符串形式；名称不是合法的 UTF-8 时为 `None`，这个目录被跳过。
fn directory_name(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

/// 一个候选技能文件没有加载成功。原因码是固定的短语，不含文件内容；条目只
/// 记文件名，不记可能带出用户主目录或项目位置的完整路径。
fn report_skipped(file: &Path, name: &str, error: AssetError) {
    tracing::warn!(
        entry = ?file.file_name().and_then(|name| name.to_str()),
        name = %name,
        reason = error.reason(),
        "skill skipped"
    );
}

/// 读取并解析一个技能文件。
///
/// `path_name` 是发现阶段按目录层级得到的名称，`is_bundle` 说明文件是目录形式
/// 的主文件还是单文件。读不出文件、名称不合法或正文为空时返回错误。
fn load_skill(
    file: &Path,
    directory: &Path,
    path_name: &str,
    is_bundle: bool,
    max_file_bytes: usize,
) -> Result<LoadedSkill, AssetError> {
    let frontmatter = read_frontmatter_file(file, max_file_bytes)?;
    // 目录形式的技能在子目录中时，名称来自目录的层级；顶层的技能可以使用
    // frontmatter 中的 `name` 覆盖由路径得到的名称。
    let name = if is_bundle && path_name.contains(':') {
        path_name.to_owned()
    } else {
        frontmatter
            .text("name")
            .unwrap_or(path_name)
            .trim()
            .to_owned()
    };
    validate_skill_name(&name)?;
    let content = frontmatter.body.trim().to_owned();
    if content.is_empty() {
        return Err(AssetError::MissingFrontmatter);
    }
    let description = description_of(&frontmatter, &content);
    let (fields, report) = parse_skill_fields(&frontmatter);
    // 取值不合法的字段已经按默认值处理，这里只提示是哪个字段被忽略了。问题的
    // 说明里可能带着文件里写的取值，所以不记录它。
    for issue in &report.issues {
        tracing::warn!(
            name = %name,
            field = %issue.field,
            line = issue.line,
            "skill field ignored"
        );
    }
    Ok(LoadedSkill {
        name,
        description,
        when_to_use: frontmatter
            .text("when_to_use")
            .or_else(|| frontmatter.text("when-to-use"))
            .map(str::to_owned),
        version: frontmatter.scalar("version"),
        path: display_path(file),
        content,
        directory: directory.to_path_buf(),
        is_bundle,
        native_path: file.to_path_buf(),
        fields,
    })
}

/// 扫描一个命令目录，返回其中全部可用的命令。
///
/// 目录里每一层的 `.md` 文件都是一份命令（至多向下 8 层），名称由文件相对于
/// `root` 的路径得到：各级目录名和去掉 `.md` 的文件名用 `:` 连接，例如
/// `team/fix.md` 是 `team:fix`。结果按路径排序。
///
/// 目录不存在或读不出来时返回空列表。名称不合法、读不出来、超过
/// `max_file_bytes`、缺少文件头或正文为空的文件被跳过。
pub fn scan_commands(root: &Path, max_file_bytes: usize) -> Vec<LoadedCommand> {
    let mut commands = Vec::new();
    walk_commands(root, root, max_file_bytes, 0, &mut commands);
    commands
}

/// 扫描一个目录，对其中每个 `.md` 文件按它相对于 `root` 的路径得到命令的名称。
fn walk_commands(
    root: &Path,
    directory: &Path,
    max_file_bytes: usize,
    depth: usize,
    commands: &mut Vec<LoadedCommand>,
) {
    if depth > MAX_COMMAND_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                // 不记录完整路径：它包含用户主目录或项目位置。条目名足以定位
                // 是哪一项出了问题。
                tracing::warn!(
                    entry = ?path.file_name().and_then(|name| name.to_str()),
                    error = %error,
                    "command entry skipped"
                );
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            walk_commands(root, &path, max_file_bytes, depth + 1, commands);
            continue;
        }
        if !metadata.is_file() || !path.extension().is_some_and(|extension| extension == "md") {
            continue;
        }
        let Some(name) = command_name(root, &path) else {
            continue;
        };
        if validate_command_name(&name).is_err() {
            continue;
        }
        match load_command(&path, &name, max_file_bytes) {
            Ok(command) => commands.push(command),
            Err(error) => {
                tracing::warn!(
                    name = %name,
                    reason = error.reason(),
                    "command skipped"
                );
            }
        }
    }
}

/// 命令的名称：文件相对于 `root` 的各级目录名和去掉 `.md` 的文件名，用 `:`
/// 连接。路径中含有 `..`、不是合法的 UTF-8，或者去掉扩展名后没有名称时为
/// `None`。
fn command_name(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return None;
        };
        let text = part.to_str()?.trim();
        if text.is_empty() || text == "." || text == ".." {
            return None;
        }
        parts.push(text.to_owned());
    }
    let last = parts.pop()?;
    let stem = last.strip_suffix(".md").unwrap_or(&last);
    if stem.is_empty() {
        return None;
    }
    parts.push(stem.to_owned());
    Some(parts.join(":"))
}

/// 读取并解析一个命令文件。读不出文件或正文为空时返回错误；名称由发现阶段
/// 给出并校验过，这里不再校验。
///
/// 文件头可以省略：文件不以 `---` 开头时，整个文件都是正文，用途说明取正文
/// 的第一行，其余字段都按没有声明处理。
fn load_command(
    path: &Path,
    name: &str,
    max_file_bytes: usize,
) -> Result<LoadedCommand, AssetError> {
    let frontmatter = read_command_frontmatter(path, max_file_bytes)?;
    let content = frontmatter.body.trim().to_owned();
    if content.is_empty() {
        return Err(AssetError::MissingFrontmatter);
    }
    let description = description_of(&frontmatter, &content);
    let (mut fields, report) = parse_command_fields(&frontmatter);
    // 自动补全的参数提示取决于正文中的占位符，所以在加载时推导一次。
    fields.hints = placeholder_hints(&frontmatter.body, &fields);
    // 取值不合法的字段已经按默认值处理，这里只提示是哪个字段被忽略了。问题的
    // 说明里可能带着文件里写的取值，所以不记录它。
    for issue in &report.issues {
        tracing::warn!(
            name = %name,
            field = %issue.field,
            line = issue.line,
            "command field ignored"
        );
    }
    Ok(LoadedCommand {
        name: name.to_owned(),
        description,
        path: display_path(path),
        content,
        directory: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        native_path: path.to_path_buf(),
        fields,
    })
}

/// 读取命令文件的文件头。文件不以 `---` 开头时没有文件头，整个文件都是正文。
///
/// 只有“缺少文件头”这一种情况按上述方式处理；文件头本身写坏了（例如 YAML
/// 格式错误、内容不是键值对）仍然返回错误，这样的文件不应当被当成正文执行。
fn read_command_frontmatter(path: &Path, max_file_bytes: usize) -> Result<Frontmatter, AssetError> {
    let raw = read_text_file(path, max_file_bytes)?;
    match parse_frontmatter(&raw) {
        Ok(frontmatter) => Ok(frontmatter),
        Err(AssetError::MissingFrontmatter) => Ok(Frontmatter {
            body: raw,
            ..Frontmatter::default()
        }),
        Err(error) => Err(error),
    }
}

/// 用途说明：文件头中的 `description`，没有写时取正文的第一行；至多保留
/// [`MAX_DESCRIPTION_CHARS`] 个字符。
fn description_of(frontmatter: &Frontmatter, content: &str) -> String {
    frontmatter
        .text("description")
        .map(str::to_owned)
        .unwrap_or_else(|| first_line(content))
        .chars()
        .take(MAX_DESCRIPTION_CHARS)
        .collect()
}

/// 正文的第一行非空内容，去掉行首的 `#` 标记和首尾空白。
fn first_line(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "../tests/unit/loaders/tests.rs"]
mod tests;
