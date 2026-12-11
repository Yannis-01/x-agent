//! 斜杠命令抽象层：一个由其他插件向其注册命令的注册表。
//!
//! 注册表本身不实现业务命令。功能插件（skill、command、MCP 等）在各自的 `apply`
//! 阶段查找该 Service 并注册自己的 handler；斜杠命令插件只自带一条内置的
//! `/reload`，用于触发宿主的重载。斜杠命令直接在宿主上执行，除非
//! handler 明确转发，否则不会产生模型消息。

use std::{future::Future, pin::Pin};

/// 命令名由 ASCII 字母（区分大小写）、数字、`-`、`_` 或 `:` 组成，不含前导
/// 斜杠（如 `skills`、`Review-Rule`、`team:fix`）。`:` 是文件型命令资产使用的
/// 命名空间分隔符。别名遵循同一规则。
///
/// 这里的规则与文件型资产的名称校验一致（`is_ascii_alphanumeric`）：资产目录
/// 接受的名称，注册表也必须接受，否则目录里能列出的资产无法通过斜杠入口
/// 调用。
pub fn valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || character == '-'
                || character == '_'
                || character == ':'
        })
}

/// 一条可调用的斜杠命令。handler 接收命令名之后的原始文本，返回结果交给
/// 调用方展示。
///
/// 使用装箱 Future 使该 trait 支持 dyn，注册表才能持有多个插件贡献的
/// `Arc<dyn SlashCommandHandler>`。
pub trait SlashCommandHandler: Send + Sync + 'static {
    /// 执行一次调用。`raw_args` 是名称之后的原始参数文本。
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;
}

/// 一次调用的身份信息和取消令牌。handler 不得在调用结束后继续持有该上下文。
pub struct SlashCommandContext<'a> {
    /// 发起调用的会话；不是由会话发起时为 `None`。
    pub session_id: Option<&'a str>,
    /// 这次调用对应的工作目录。项目级的技能和命令随它变化；`None` 表示
    /// 进程的当前工作目录。
    pub directory: Option<&'a std::path::Path>,
    /// 取消令牌：调用方取消或服务停止时触发。
    pub cancellation: core_contracts::CancellationToken,
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// 一次斜杠命令调用的结果：直接展示给用户的文本，或者要提交给模型的内容。
pub enum SlashCommandResult {
    /// 直接展示给用户的文本；不会发送给模型。
    Text(String),
    /// 作为用户 Turn 提交给模型的内容，效果等同于用户手动输入。文件型提示词
    /// 资产使用它，使 `/team:fix 42` 的行为等同于粘贴渲染后的提示词。
    Submit(String),
}

/// 执行或登记斜杠命令失败的种类。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SlashCommandError {
    /// 没有登记过这个命令。
    #[error("command /{0} is not registered")]
    Unknown(String),
    /// 命令的名称不合法。
    #[error("command name {0:?} is invalid")]
    InvalidName(String),
    /// 同一个名称已经登记过。
    #[error("command /{0} is already registered")]
    Conflict(String),
    /// 命令存在，但调用方不能调用它：对用户关闭的技能或命令，或者模型
    /// 不能加载的技能。
    #[error("command /{0} is not available to the caller")]
    NotInvocable(String),
    /// 调用时给出的参数不合法。
    #[error("command /{0} produced an invalid argument: {1}")]
    InvalidArgument(String, String),
    /// 命令在执行过程中失败。
    #[error("command /{0} failed: {1}")]
    Failed(String, String),
}

/// 提示词资产的正文中代表全部调用参数的占位符。
pub const ARGUMENTS_PLACEHOLDER: &str = "$ARGUMENTS";
/// 全部参数的另一种写法。
pub const ALL_ARGUMENTS_PLACEHOLDER: &str = "$*";
/// 内置变量：技能或命令文件所在的目录。
pub const SKILL_DIR_VARIABLE: &str = "CODEAGENT3_SKILL_DIR";
/// 内置变量：当前会话的编号。
pub const SESSION_ID_VARIABLE: &str = "CODEAGENT3_SESSION_ID";

/// 把用户在 `/名称` 之后输入的参数拆成位置参数：按空白拆分，引号里面的
/// 内容保持完整，并且去掉引号。
pub fn split_arguments(raw_args: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut has_current = false;
    for character in raw_args.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => current.push(character),
            None if character == '"' || character == '\'' => {
                quote = Some(character);
                has_current = true;
            }
            None if character.is_whitespace() => {
                if has_current {
                    arguments.push(std::mem::take(&mut current));
                }
                has_current = false;
            }
            None => {
                current.push(character);
                has_current = true;
            }
        }
    }
    if has_current {
        arguments.push(current);
    }
    arguments
}

/// 正文是否含有参数占位符：`$ARGUMENTS`（任何形式）、`$*`、`$N`，或者在
/// `declared` 中声明的 `$名称`。
///
/// 正文含有任何一种占位符时，参数通过占位符交给模型；只有完全没有占位符
/// 时才把参数附在正文之后。
fn has_any_placeholder(body: &str, declared: &[String]) -> bool {
    let mut rest = body;
    while let Some(start) = rest.find('$') {
        let after = &rest[start + 1..];
        if after.starts_with('*')
            || after.starts_with("ARGUMENTS")
            || after.starts_with(|character: char| character.is_ascii_digit())
        {
            return true;
        }
        let name: String = after
            .chars()
            .take_while(|character| character.is_alphanumeric() || *character == '_')
            .collect();
        if declared.contains(&name) {
            return true;
        }
        rest = after;
    }
    false
}

/// 渲染正文时需要的信息。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rendering<'a> {
    /// 文件头的 `arguments` 中声明的名称。第 n 个名称对应第 n 个位置参数，
    /// 正文用 `$名称` 引用。
    pub declared: &'a [String],
    /// 位置参数，通常来自 [`split_arguments`]。
    pub arguments: &'a [String],
    /// 用户输入的原始参数文本，首尾空白已去掉。它替换代表全部参数的占位符。
    pub raw_arguments: &'a str,
    /// 内置变量的取值：`(名称, 取值)`。没有给出取值的变量原样保留。
    pub variables: &'a [(&'a str, &'a str)],
}

impl<'a> Rendering<'a> {
    fn variable(&self, name: &str) -> Option<&'a str> {
        self.variables
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    }

    fn argument(&self, index: usize) -> &'a str {
        self.arguments.get(index).map(String::as_str).unwrap_or("")
    }

    fn named(&self, name: &str) -> Option<&'a str> {
        self.declared
            .iter()
            .position(|declared| declared == name)
            .map(|index| self.argument(index))
    }
}

/// 把一项技能或命令的正文与调用参数组合成提交给模型的内容。
///
/// 替换规则来自设计：
///
/// - `$ARGUMENTS` 和 `$*` 替换为用户输入的全部参数；
/// - `$ARGUMENTS[N]` 和 `$N` 替换为第 N 个位置参数，从 0 开始；
/// - `$名称` 替换为 `arguments` 中声明的同名参数；
/// - 正文没有任何参数占位符却传入了参数时，先把参数附在正文之后并标明；
///   再做上面的替换；
/// - `${CODEAGENT3_SKILL_DIR}` 这类内置变量在给出了取值时替换，否则原样保留；
/// - 格式不正确的占位符（例如 `$ARGUMENTS[abc]`）原样保留。
///
/// 没有参数、也没有占位符时，正文原样返回。
pub fn render(body: &str, rendering: &Rendering<'_>) -> String {
    let mut source = body.to_owned();
    let raw_arguments = rendering.raw_arguments.trim();
    if !has_any_placeholder(body, rendering.declared) && !raw_arguments.is_empty() {
        // 正文末尾的空白先去掉，正文与参数之间恰好空一行。
        source = format!("{}\n\n命令参数：\n{}\n", body.trim_end(), raw_arguments);
    }
    let mut out = String::with_capacity(source.len());
    let mut characters = source.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if character != '$' {
            out.push(character);
            continue;
        }
        let after = &source[index + '$'.len_utf8()..];
        // `${变量}`：只替换给出了取值的变量。
        if let Some(inner) = after.strip_prefix('{')
            && let Some(end) = inner.find('}')
            && let Some(value) = rendering.variable(&inner[..end])
        {
            out.push_str(value);
            for _ in 0..(end + 2) {
                characters.next();
            }
            continue;
        }
        // A `${` that is not a variable with a value stays as written.
        if after.starts_with('{') {
            out.push('$');
            continue;
        }
        // `$ARGUMENTS` 与 `$ARGUMENTS[N]`。
        if let Some(tail) = after.strip_prefix("ARGUMENTS") {
            if tail.starts_with('[') {
                // 方括号里的内容必须是数字，否则整个占位符原样保留。
                let indexed = tail
                    .find(']')
                    .filter(|end| tail[1..*end].parse::<usize>().is_ok());
                match indexed {
                    Some(end) => {
                        let position = tail[1..end].parse::<usize>().unwrap();
                        out.push_str(rendering.argument(position));
                        // 跳过 `ARGUMENTS[N]`：8 个字符，再加上方括号和其中的数字。
                        for _ in 0..("ARGUMENTS".chars().count() + end + 1) {
                            characters.next();
                        }
                        continue;
                    }
                    None => {
                        out.push('$');
                        continue;
                    }
                }
            }
            out.push_str(raw_arguments);
            for _ in 0.."ARGUMENTS".chars().count() {
                characters.next();
            }
            continue;
        }
        // `$*`。
        if after.starts_with('*') {
            out.push_str(raw_arguments);
            characters.next();
            continue;
        }
        // `$N`：位置参数。
        let digits: String = after
            .chars()
            .take_while(|character| character.is_ascii_digit())
            .collect();
        if let Ok(position) = digits.parse::<usize>() {
            out.push_str(rendering.argument(position));
            for _ in 0..digits.chars().count() {
                characters.next();
            }
            continue;
        }
        // `$名称`：在 `arguments` 中声明的命名参数。名称是完整的标识符。
        let name: String = after
            .chars()
            .take_while(|character| character.is_alphanumeric() || *character == '_')
            .collect();
        if !name.is_empty()
            && !name.starts_with(|character: char| character.is_ascii_digit())
            && let Some(value) = rendering.named(&name)
        {
            out.push_str(value);
            for _ in 0..name.chars().count() {
                characters.next();
            }
            continue;
        }
        out.push('$');
    }
    out
}

/// 把一项技能或命令的正文与用户在 `/名称` 之后输入的参数组合成提交给模型的
/// 内容。它是 [`render`] 的简化形式：不声明命名参数，也不替换内置变量。
pub fn command_input(body: &str, raw_args: &str) -> String {
    let arguments = split_arguments(raw_args);
    render(
        body,
        &Rendering {
            declared: &[],
            arguments: &arguments,
            raw_arguments: raw_args,
            variables: &[],
        },
    )
}
