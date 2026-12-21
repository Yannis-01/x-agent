//! 技能与命令的文件头中，与调用策略有关的字段：解析、默认值和校验。
//!
//! 这些字段在技能和命令中的含义相同，所以解析逻辑只写一份。解析时遇到
//! 不合法的取值不会让整个文件失败：字段取默认值，同时返回一条带字段名和
//! 行号的问题记录，校验接口把它们原样报告给调用方。
//!
//! 字段名同时接受三种写法：设计中的短横线形式（`disable-model-invocation`）、
//! 下划线形式（`disable_model_invocation`）和小驼峰形式
//! （`disableModelInvocation`）。
//!
//! # 调用策略字段何时生效
//!
//! 技能和命令的模块让下面七个字段生效：
//!
//! - `hooks`：技能或命令被加载时，它在加载它的那个会话里登记为会话级的钩子，
//!   见 `skill_command_contracts::frontmatter_hooks`。
//! - `paths`（仅技能）：带路径条件的技能在读写文件的工具碰到匹配的文件之后才
//!   可用，由技能目录激活。
//! - `shell`：正文里的内联命令在提交之前执行，这个字段指定执行它们的 shell。
//!   内联命令默认关闭，由配置项 `allowInlineShellInSkills` 控制，见
//!   `skill_command_contracts::inline_shell`。
//! - `disallowed-tools`：技能或命令被执行的那一次运行里，发给模型的工具清单
//!   不包含这些工具，见 `skill_command_contracts::tool_policy`。只有工具名的
//!   写法这样处理；带有参数条件的写法（如 `Read(secret.txt)`）登记为这一次
//!   运行的拒绝规则，由权限模块拒绝，对不经过模型的工具调用同样有效。
//! - `allowed-tools`：技能或命令被执行的那一次运行里，列出的工具免确认使用。
//!   它们登记为这一次运行的允许规则，由权限模块裁决，运行结束后由权限模块
//!   删除。它不缩小可用的工具范围。规则按权限模块的写法解释：`Read` 放行
//!   整个工具，`Bash(git status)` 只放行这一条命令，`Bash(git:*)` 放行以它
//!   开头的命令。写法无效的条目被跳过，并记一条警告。
//! - `context`：写成 `fork` 时，用户输入 `/名称` 调用的正文不提交到当前会话，
//!   而是交给一个后台子代理执行，子代理结束后结果作为新的输入回到会话，见
//!   `skill_command_contracts::subtask`。调用没有会话、或者派发模块不可用时，
//!   退回到在当前对话中执行。模型通过 Skill 工具加载时，正文照常返回给模型，
//!   这个字段不起作用。
//! - `agent`：`context: fork` 时执行的子代理类型；没有写时使用通用子代理。
//!   类型不存在时，调用被拒绝并说明原因。
//!
//! 下面这些字段已经解析并校验，通过技能和命令的摘要提供给调用方，但它们的
//! 效果需要其他模块的能力。2026-12-15 核对仓库时这些能力还没有提供，所以
//! 调用点只是读取字段，没有据此改变行为：
//!
//! | 字段 | 等待的能力 | 负责的模块 |
//! |---|---|---|
//! | `model`、`effort` | 只覆盖当前这一轮的模型和推理力度；运行时明确规定每次请求不能改写模型，推理力度也不能随普通的输入请求传递 | 对话运行时 |
//!
//! 兼容来源（`.claude`、`.agents`、`.opencode` 目录）的发现有同样的情况：
//! 技能和命令的目录已经支持登记这样的来源（作用域是 `ExtensionScope::Compat`），
//! 但扫描这些目录的模块还没有提供。

use crate::frontmatter::Frontmatter;
use serde_yaml::Value;
use std::collections::BTreeMap;

/// 技能或命令的正文在哪里执行。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RunContext {
    /// 在当前对话中执行。
    #[default]
    Inline,
    /// 在分叉出的子代理中执行。
    Fork,
}

/// 文件中内联 shell 命令块使用的 shell。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shell {
    /// Bash，也就是 POSIX shell 的写法。
    Bash,
    /// PowerShell。
    PowerShell,
}

impl Shell {
    /// 文件头中的写法：`bash` 或 `powershell`。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::PowerShell => "powershell",
        }
    }
}

/// 技能与命令共用的调用策略字段。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Policy {
    /// `argument-hint`：自动补全时显示的参数提示。
    pub argument_hint: Option<String>,
    /// `arguments`：命名位置参数的名称，正文用 `$名称` 引用。
    pub arguments: Vec<String>,
    /// `disable-model-invocation`：模型看不到它。它不出现在注入上下文的清单中，
    /// 模型只能通过技能搜索发现它。
    pub disable_model_invocation: bool,
    /// `disable-model-execution`：模型不能调用它。即使模型知道名称，Skill 工具
    /// 也拒绝为模型加载它。
    pub disable_model_execution: bool,
    /// `user-invocable`：能否通过 `/名称` 调用，默认可以。
    pub user_invocable: bool,
    /// `allowed-tools`：执行期间免确认使用的工具。
    pub allowed_tools: Vec<String>,
    /// `disallowed-tools`：执行期间禁用的工具，优先于白名单。
    pub disallowed_tools: Vec<String>,
    /// `model`：执行期间使用的模型。
    pub model: Option<String>,
    /// `effort`：执行期间使用的推理力度。
    pub effort: Option<String>,
    /// `context`：正文的执行位置。
    pub context: RunContext,
    /// `agent`：`context: fork` 时使用的子代理类型。
    pub agent: Option<String>,
    /// `hooks`：技能或命令被加载之后，在加载它的会话里生效的钩子。键是钩子事件
    /// 的名称（例如 `PreToolUse`），值是匹配块的列表；块的结构由钩子模块定义。
    pub hooks: BTreeMap<String, Vec<Value>>,
    /// `shell`：内联 shell 命令块使用的 shell。
    pub shell: Option<Shell>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            argument_hint: None,
            arguments: Vec::new(),
            disable_model_invocation: false,
            disable_model_execution: false,
            user_invocable: true,
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            model: None,
            effort: None,
            context: RunContext::Inline,
            agent: None,
            hooks: BTreeMap::new(),
            shell: None,
        }
    }
}

/// 技能文件的全部策略字段。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SkillFields {
    /// 技能和命令共用的调用策略字段。
    pub policy: Policy,
    /// `paths`：只有用户读写的文件匹配其中任一模式时，技能才会自动激活。
    pub paths: Vec<String>,
}

/// 命令文件的全部策略字段。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandFields {
    /// 技能和命令共用的调用策略字段。
    pub policy: Policy,
    /// `name`：只用于显示，不影响触发名。
    pub display_name: Option<String>,
    /// `hide-from-slash-command-tool`：不出现在给模型的清单中，也不出现在
    /// 用户的补全列表中。
    pub hide_from_slash_command_tool: bool,
    /// `version`：版本字符串，由市场安装时写入。
    pub version: Option<String>,
    /// 自动补全时显示的参数提示，由 `argument-hint` 或正文中的占位符推导。
    pub hints: Vec<String>,
}

/// 一个字段的问题：字段名、在文件中的行号、说明和修改建议。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldIssue {
    /// 出问题的字段名，使用短横线的写法，例如 `disable-model-invocation`。
    pub field: String,
    /// 从 1 开始的文件行号。找不到对应的行时为 `None`。
    pub line: Option<u64>,
    /// 问题的说明。
    pub message: String,
    /// 修改建议；没有固定的建议时为 `None`。
    pub suggestion: Option<&'static str>,
}

/// 一次解析或校验得到的全部问题。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FieldReport {
    /// 发现的全部问题；为空表示各个字段都合法。
    pub issues: Vec<FieldIssue>,
}

impl FieldReport {
    /// 没有发现任何问题时为 `true`。
    pub fn is_valid(&self) -> bool {
        self.issues.is_empty()
    }

    fn push(
        &mut self,
        field: &str,
        line: Option<u64>,
        message: impl Into<String>,
        suggestion: Option<&'static str>,
    ) {
        self.issues.push(FieldIssue {
            field: field.to_owned(),
            line,
            message: message.into(),
            suggestion,
        });
    }
}

/// 在文件头中查找一个字段，依次尝试三种写法。
fn lookup<'a>(frontmatter: &'a Frontmatter, key: &str) -> Option<&'a Value> {
    let snake = key.replace('-', "_");
    let camel = {
        let mut out = String::new();
        let mut upper = false;
        for character in snake.chars() {
            if character == '_' {
                upper = true;
            } else if upper {
                out.extend(character.to_uppercase());
                upper = false;
            } else {
                out.push(character);
            }
        }
        out
    };
    frontmatter
        .values
        .get(key)
        .or_else(|| frontmatter.values.get(&snake))
        .or_else(|| frontmatter.values.get(&camel))
        .or_else(|| {
            // `key` 本身是短横线形式；调用方传入下划线形式时也要能找到。
            let hyphen = key.replace('_', "-");
            frontmatter.values.get(&hyphen)
        })
}

/// 字段在文件中的行号。文件头从第 1 行的 `---` 开始，所以 YAML 文本的第一行
/// 是文件的第 2 行。只认顶格书写的键。
fn line_of(frontmatter: &Frontmatter, key: &str) -> Option<u64> {
    let snake = key.replace('-', "_");
    frontmatter
        .yaml
        .lines()
        .position(|line| {
            let Some((head, _)) = line.split_once(':') else {
                return false;
            };
            let head = head
                .trim()
                .trim_matches(|quote| quote == '"' || quote == '\'');
            head == key || head == snake
        })
        .map(|index| index as u64 + 2)
}

fn non_empty(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// 按逗号和空白拆分一个字符串，括号里面的内容不会被拆开，所以
/// `Bash(git status)` 这样的工具规则保持完整。
fn split_list(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut depth: usize = 0;
    for character in text.chars() {
        match character {
            '(' => {
                depth += 1;
                current.push(character);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(character);
            }
            ',' | ' ' | '\t' | '\n' | '\r' if depth == 0 => {
                if !current.trim().is_empty() {
                    items.push(current.trim().to_owned());
                }
                current.clear();
            }
            _ => current.push(character),
        }
    }
    if !current.trim().is_empty() {
        items.push(current.trim().to_owned());
    }
    items
}

fn string_list(value: &Value) -> Result<Vec<String>, ()> {
    match value {
        Value::String(text) => Ok(split_list(text)),
        Value::Sequence(items) => items
            .iter()
            .map(|item| match non_empty(item) {
                Some(text) => Ok(text),
                None => Err(()),
            })
            .collect(),
        _ => Err(()),
    }
}

/// `arguments` 字段的取值：命名参数中为空或是纯数字的名称不生效，直接忽略，
/// 不算错误。只有字段的类型不对时才报告问题。
fn argument_names(value: &Value) -> Result<Vec<String>, ()> {
    let names = match value {
        Value::String(text) => split_list(text),
        Value::Sequence(items) => items.iter().filter_map(non_empty).collect(),
        _ => return Err(()),
    };
    Ok(names
        .into_iter()
        .filter(|name| !name.chars().all(|character| character.is_ascii_digit()))
        .collect())
}

/// 通配符模式的基本语法检查：方括号和花括号成对出现。
///
/// 设计只要求在语法错误时忽略 `paths` 字段，没有规定完整的语法，所以这里
/// 只检查明显不成对的情况。
pub fn glob_is_valid(pattern: &str) -> bool {
    let (mut brackets, mut braces) = (0_i64, 0_i64);
    let mut escaped = false;
    for character in pattern.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '[' => brackets += 1,
            ']' => {
                brackets -= 1;
                if brackets < 0 {
                    return false;
                }
            }
            '{' => braces += 1,
            '}' => {
                braces -= 1;
                if braces < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    brackets == 0 && braces == 0 && !pattern.contains('\0')
}

fn bool_field(frontmatter: &Frontmatter, key: &str, report: &mut FieldReport) -> Option<bool> {
    let value = lookup(frontmatter, key)?;
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => match text.trim() {
            "true" => Some(true),
            "false" => Some(false),
            _ => {
                report.push(
                    key,
                    line_of(frontmatter, key),
                    "the value must be true or false",
                    Some("write `true` or `false`"),
                );
                None
            }
        },
        _ => {
            report.push(
                key,
                line_of(frontmatter, key),
                "the value must be true or false",
                Some("write `true` or `false`"),
            );
            None
        }
    }
}

fn text_field(frontmatter: &Frontmatter, key: &str, report: &mut FieldReport) -> Option<String> {
    let value = lookup(frontmatter, key)?;
    match non_empty(value) {
        Some(text) => Some(text),
        None => {
            report.push(
                key,
                line_of(frontmatter, key),
                "the value must be a non-empty string",
                None,
            );
            None
        }
    }
}

fn list_field(frontmatter: &Frontmatter, key: &str, report: &mut FieldReport) -> Vec<String> {
    let Some(value) = lookup(frontmatter, key) else {
        return Vec::new();
    };
    match string_list(value) {
        Ok(items) => items
            .into_iter()
            .map(|item| crate::compat::normalize_legacy_tool_rule(&item))
            .collect(),
        Err(()) => {
            report.push(
                key,
                line_of(frontmatter, key),
                "the value must be a string or a list of strings",
                Some("separate items with commas, or write one item per line starting with `-`"),
            );
            Vec::new()
        }
    }
}

/// 解析技能与命令共用的调用策略字段。
pub fn parse_policy(frontmatter: &Frontmatter) -> (Policy, FieldReport) {
    let mut report = FieldReport::default();
    let mut policy = Policy {
        argument_hint: text_field(frontmatter, "argument-hint", &mut report),
        // 名称为空或者是纯数字的命名参数不生效，直接忽略，不算错误。
        arguments: match lookup(frontmatter, "arguments") {
            Some(value) => match argument_names(value) {
                Ok(names) => names,
                Err(()) => {
                    report.push(
                        "arguments",
                        line_of(frontmatter, "arguments"),
                        "the value must be a string or a list of strings",
                        Some("separate names with commas, or write one name per line starting with `-`"),
                    );
                    Vec::new()
                }
            },
            None => Vec::new(),
        },
        disable_model_invocation: bool_field(frontmatter, "disable-model-invocation", &mut report)
            .unwrap_or(false),
        disable_model_execution: bool_field(frontmatter, "disable-model-execution", &mut report)
            .unwrap_or(false),
        user_invocable: bool_field(frontmatter, "user-invocable", &mut report).unwrap_or(true),
        allowed_tools: list_field(frontmatter, "allowed-tools", &mut report),
        disallowed_tools: list_field(frontmatter, "disallowed-tools", &mut report),
        model: text_field(frontmatter, "model", &mut report),
        effort: text_field(frontmatter, "effort", &mut report),
        context: RunContext::Inline,
        agent: text_field(frontmatter, "agent", &mut report),
        hooks: BTreeMap::new(),
        shell: None,
    };
    if let Some(context) = text_field(frontmatter, "context", &mut report) {
        match context.as_str() {
            "fork" => policy.context = RunContext::Fork,
            "inline" => {}
            other => report.push(
                "context",
                line_of(frontmatter, "context"),
                format!("unknown context {other:?}"),
                Some("use `fork` or `inline`"),
            ),
        }
    }
    if let Some(value) = lookup(frontmatter, "hooks") {
        match value {
            // 结构与钩子模块读取配置时相同：事件名对应一组匹配块。
            Value::Mapping(events) => {
                for (event, blocks) in events {
                    let Some(event) = non_empty(event) else {
                        continue;
                    };
                    match blocks {
                        Value::Sequence(blocks) => {
                            policy.hooks.insert(event, blocks.clone());
                        }
                        _ => report.push(
                            "hooks",
                            line_of(frontmatter, "hooks"),
                            format!("the blocks of `{event}` must be a list"),
                            Some("write one block per line starting with `-`"),
                        ),
                    }
                }
            }
            _ => report.push(
                "hooks",
                line_of(frontmatter, "hooks"),
                "the value must be a mapping from hook events to lists of blocks".to_owned(),
                Some("write an event name such as `PreToolUse:` followed by a list"),
            ),
        }
    }
    if let Some(shell) = text_field(frontmatter, "shell", &mut report) {
        match shell.to_ascii_lowercase().as_str() {
            "bash" => policy.shell = Some(Shell::Bash),
            "powershell" => policy.shell = Some(Shell::PowerShell),
            other => report.push(
                "shell",
                line_of(frontmatter, "shell"),
                format!("unknown shell {other:?}"),
                Some("use `bash` or `powershell`"),
            ),
        }
    }
    (policy, report)
}

/// 解析技能文件的全部策略字段。
pub fn parse_skill_fields(frontmatter: &Frontmatter) -> (SkillFields, FieldReport) {
    let (policy, mut report) = parse_policy(frontmatter);
    let paths = list_field(frontmatter, "paths", &mut report);
    // 设计规定：通配符语法错误时忽略整个 `paths` 字段，技能仍然可以手动调用。
    let paths = if paths.iter().all(|pattern| glob_is_valid(pattern)) {
        paths
    } else {
        report.push(
            "paths",
            line_of(frontmatter, "paths"),
            "a pattern is not valid and the field is ignored",
            Some("check that `[` and `]`, `{` and `}` are paired in every pattern"),
        );
        Vec::new()
    };
    (SkillFields { policy, paths }, report)
}

/// 解析命令文件的全部策略字段。
pub fn parse_command_fields(frontmatter: &Frontmatter) -> (CommandFields, FieldReport) {
    let (policy, mut report) = parse_policy(frontmatter);
    let display_name = text_field(frontmatter, "name", &mut report);
    let hide_from_slash_command_tool =
        bool_field(frontmatter, "hide-from-slash-command-tool", &mut report).unwrap_or(false);
    (
        CommandFields {
            hide_from_slash_command_tool,
            display_name,
            version: text_field(frontmatter, "version", &mut report),
            hints: Vec::new(),
            policy,
        },
        report,
    )
}

/// 自动补全时显示的参数提示 `hints`：文件头声明了 `argument-hint` 时只有
/// 这一项；否则按第一次出现的顺序列出正文中的参数占位符（`$ARGUMENTS`、
/// `$*`、`$N`、`$ARGUMENTS[N]`，以及在 `arguments` 中声明的 `$名称`）。
pub fn placeholder_hints(body: &str, fields: &CommandFields) -> Vec<String> {
    if let Some(hint) = &fields.policy.argument_hint {
        return vec![hint.clone()];
    }
    let mut hints: Vec<String> = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find('$') {
        let after = &rest[start + 1..];
        // `(提示, 在 `after` 中占用的字节数)`；没有识别出占位符时为 `None`。
        let found = match after.strip_prefix("ARGUMENTS") {
            Some(tail) if tail.starts_with('[') => tail
                .find(']')
                .filter(|end| tail[1..*end].parse::<usize>().is_ok())
                .map(|end| {
                    (
                        format!("$ARGUMENTS[{}]", &tail[1..end]),
                        "ARGUMENTS".len() + end + 1,
                    )
                }),
            Some(_) => Some(("$ARGUMENTS".to_owned(), "ARGUMENTS".len())),
            None if after.starts_with('*') => Some(("$*".to_owned(), 1)),
            None => {
                let digits: String = after
                    .chars()
                    .take_while(|character| character.is_ascii_digit())
                    .collect();
                if !digits.is_empty() {
                    Some((format!("${digits}"), digits.len()))
                } else {
                    let name: String = after
                        .chars()
                        .take_while(|character| character.is_alphanumeric() || *character == '_')
                        .collect();
                    fields
                        .policy
                        .arguments
                        .contains(&name)
                        .then(|| (format!("${name}"), name.len()))
                }
            }
        };
        match found {
            Some((hint, length)) => {
                if !hints.contains(&hint) {
                    hints.push(hint);
                }
                rest = &after[length..];
            }
            None => rest = after,
        }
    }
    hints
}

/// 技能和命令共有的基础校验：名称是字符串、正文不为空、描述可以确定。
fn check_common(frontmatter: &Frontmatter, body: &str, report: &mut FieldReport) {
    if let Some(value) = lookup(frontmatter, "name") {
        match non_empty(value) {
            None => {
                report.push(
                    "name",
                    line_of(frontmatter, "name"),
                    "the value must be a string",
                    None,
                );
            }
            // 校验接口必须使用与加载器相同的名称规则，否则用户拿到的结论与
            // 资产实际能否被加载不一致。
            Some(name) => {
                if crate::validate_skill_name(&name).is_err() {
                    report.push(
                        "name",
                        line_of(frontmatter, "name"),
                        "the name is not a valid asset name",
                        Some("use 1 to 128 ASCII letters, digits, `-`, `_` or `:`"),
                    );
                }
            }
        }
    }
    if body.trim().is_empty() {
        report.push(
            "description",
            line_of(frontmatter, "description"),
            "the file has no description and no body",
            Some("add a `description` or write instructions in the body"),
        );
        return;
    }
    if lookup(frontmatter, "description").is_some_and(|value| non_empty(value).is_none()) {
        report.push(
            "description",
            line_of(frontmatter, "description"),
            "the value must be a string",
            None,
        );
    }
}

/// 读取并校验一个技能文件，返回全部问题；文件读不出来时返回错误。
pub fn validate_skill_file(path: &std::path::Path) -> Result<FieldReport, crate::AssetError> {
    let frontmatter = crate::read_frontmatter_file(path, crate::DEFAULT_MAX_FILE_BYTES)?;
    let (_, mut report) = parse_skill_fields(&frontmatter);
    check_common(&frontmatter, &frontmatter.body, &mut report);
    Ok(report)
}

/// 读取并校验一个命令文件，返回全部问题；文件读不出来时返回错误。
pub fn validate_command_file(path: &std::path::Path) -> Result<FieldReport, crate::AssetError> {
    let frontmatter = crate::read_frontmatter_file(path, crate::DEFAULT_MAX_FILE_BYTES)?;
    let (_, mut report) = parse_command_fields(&frontmatter);
    check_common(&frontmatter, &frontmatter.body, &mut report);
    Ok(report)
}

#[cfg(test)]
#[path = "../tests/unit/policy/tests.rs"]
mod tests;
