//! 命令预处理：拆分子命令、去掉环境变量前缀、规范化 PowerShell 参数，以及内容模式的匹配。
use std::path::Path;

/// 判断字符是否为引号，用于拆分时跳过引号里的分隔符。
fn is_quote(c: char) -> bool {
    c == '\'' || c == '"' || c == '`'
}

/// 把一条命令拆成一条条会被执行的命令：优先按语法树拆分，语法分析不可用时按分隔符拆分。
pub fn split_permission_command(command: &str, shell: CommandShell) -> Vec<String> {
    if let Some(parts) = super::parse_permission_command::split_by_syntax(command, shell) {
        return parts;
    }
    split_by_separators(command)
}

/// 按分隔符拆分的备用办法：引号里的分隔符不算。
fn split_by_separators(command: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = command.chars().peekable();
    let mut quote = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            current.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        if is_quote(c) {
            quote = Some(c);
            current.push(c);
            continue;
        }
        let boundary = match c {
            ';' | '\n' | '|' => true,
            '&' => {
                if chars.peek() == Some(&'&') {
                    chars.next();
                } else {
                    // 单个 & 不拆分，保留原样。
                    current.push(c);
                    continue;
                }
                true
            }
            _ => false,
        };
        if boundary {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    let mut result = Vec::new();
    for part in parts {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            result.push(trimmed.to_owned());
        }
    }
    result
}

/// 按空白切分单词，引号内的空白保留为一个单词，并去掉成对引号。
pub fn split_command_tokens(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for c in command.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            None => {
                if is_quote(c) {
                    quote = Some(c);
                } else if c.is_whitespace() {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(c);
                }
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 去掉命令开头的环境变量赋值，例如 `FOO=bar rm -rf /` 变为 `rm -rf /`。
pub fn strip_env_prefix(tokens: &mut [String]) -> &[String] {
    let mut start = 0;
    while start < tokens.len() && is_env_assignment(&tokens[start]) {
        start += 1;
    }
    &tokens[start..]
}

/// 规范化 PowerShell 参数缩写：`-r`、`-Rec`、`-Recur` 都视为 `-Recurse`；`-F`、`-Fo` 视为 `-Force`。
fn normalize_powershell_token(token: &str) -> String {
    if let Some(rest) = token.strip_prefix('-')
        && !rest.starts_with('-')
    {
        let lower = rest.to_ascii_lowercase();
        if "recurse".starts_with(&lower) && lower.len() >= 2 {
            return "-Recurse".into();
        }
        if "force".starts_with(&lower) && lower.len() >= 2 {
            return "-Force".into();
        }
    }
    token.to_owned()
}

/// 规范化一条子命令的单词：去环境变量前缀；PowerShell 另做小写和参数缩写还原。
pub fn normalize_command(command: &str, shell: CommandShell) -> String {
    let mut tokens = split_command_tokens(command);
    let tokens = strip_env_prefix(&mut tokens).to_vec();
    tokens
        .into_iter()
        .map(|token| match shell {
            CommandShell::PowerShell => normalize_powershell_token(&token).to_ascii_lowercase(),
            CommandShell::Bash => token,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 命令所属的 shell，决定预处理方式。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandShell {
    /// Bash：区分大小写。
    Bash,
    /// PowerShell：不区分大小写，参数可缩写。
    PowerShell,
}

/// 规范化规则模式：去掉末尾的 `:*` 写法，统一成前缀加通配符。
pub fn normalize_command_pattern(pattern: &str, shell: CommandShell) -> String {
    let pattern = pattern.trim();
    let pattern = pattern
        .strip_suffix(":*")
        .map(|p| format!("{} *", p.trim_end()))
        .unwrap_or_else(|| pattern.to_owned());
    let tokens = split_command_tokens(&pattern);
    tokens
        .into_iter()
        .map(|token| match shell {
            CommandShell::PowerShell => normalize_powershell_token(&token).to_ascii_lowercase(),
            CommandShell::Bash => token,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 通配符匹配：`*` 匹配任意字符序列，其余字符逐个相等。
fn wildcard_match(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t, mut star, mut mark) = (0, 0, None, 0);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            mark = t;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// 判断一条子命令是否匹配内容模式：精确相等、按词边界的前缀、或含 `*` 的通配符。
pub fn match_command_pattern(pattern: &str, command: &str, shell: CommandShell) -> bool {
    let pattern = normalize_command_pattern(pattern, shell);
    let command = normalize_command(command, shell);
    if pattern.contains('*') {
        return wildcard_match(
            &pattern.chars().collect::<Vec<_>>(),
            &command.chars().collect::<Vec<_>>(),
        );
    }
    command == pattern || command.starts_with(&format!("{pattern} "))
}

/// 文件路径模式匹配：支持 `*` 通配符；路径分隔符按统一方向比较。
pub fn match_file_path_pattern(pattern: &str, path: &str) -> bool {
    let normalize = |value: &str| -> String { value.replace('\\', "/") };
    let pattern = normalize(pattern);
    let path = normalize(path);
    if pattern.contains('*') {
        return wildcard_match(
            &pattern.chars().collect::<Vec<_>>(),
            &path.chars().collect::<Vec<_>>(),
        );
    }
    // 无通配符时既匹配文件本身，也匹配目录内的路径。
    path == pattern
        || path.starts_with(&format!("{}/", pattern.trim_end_matches('/')))
        || Path::new(&path).starts_with(&pattern)
}
