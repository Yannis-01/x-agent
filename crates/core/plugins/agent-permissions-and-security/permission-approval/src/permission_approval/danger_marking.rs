//! 审批请求的危险操作标记：判断一次询问是否命中危险规则，供客户端突出显示。
//!
//! 只对 Bash 和 PowerShell 工具的询问判定，其余工具不设置标记。规则来自 `is_danger` 判定设计：
//! 危险前缀（PowerShell 另含 `.exe` 变体）、破坏性 git/IaC 命令和 git 凭据泄露。剥壳层数超限时
//! 无法确认安全，按危险处理。

/// 递归剥壳的最大层数，超过后按危险处理。
const MAX_UNWRAP_DEPTH: usize = 8;

/// 判断一次 Bash 或 PowerShell 询问是否危险。
///
/// `rule_content` 是导致询问的规则内容，优先用于前缀匹配；没有时回退到 `command`。Bash 另外
/// 检查实际命令里的破坏性 git/IaC 命令和 git 凭据泄露。
pub fn is_dangerous_shell_ask(tool: &str, rule_content: Option<&str>, command: &str) -> bool {
    // 空白规则内容等同没有规则内容，回退到实际命令。
    let rule_content = rule_content.filter(|content| !content.trim().is_empty());
    match tool {
        "Bash" => {
            is_dangerous_bash_permission(rule_content, command)
                || is_destructive_git_or_infrastructure_command(command)
                || is_git_credential_command(command)
        }
        "PowerShell" => is_dangerous_powershell_permission(rule_content, command),
        _ => false,
    }
}

/// 从询问原因里取出导致询问的规则内容；没有时返回 None。
pub fn rule_content_of(reasons: &[String]) -> Option<&str> {
    reasons.iter().find_map(|reason| {
        reason
            .split_once(codeagent_plugin_permission::permission_rules::ASK_RULE_CONTENT_SEPARATOR)
            // 规则原因后面还会用“；”接上模式等原因，规则内容到第一个“；”为止。
            .map(|(_, content)| content.split('；').next().unwrap_or_default().trim())
            .filter(|content| !content.is_empty())
    })
}

/// Bash 危险前缀检查：规则内容按 5 种形态匹配；没有规则内容时按实际命令的首个命令词匹配。
fn is_dangerous_bash_permission(rule_content: Option<&str>, command: &str) -> bool {
    let Some(rule_content) = rule_content else {
        return command_starts_with_hazard(command, BASH_HAZARD_PREFIXES);
    };
    let Some(body) = normalize_rule_body(rule_content) else {
        return true;
    };
    if body == "*" {
        return true;
    }
    if is_git_credential_command(rule_content) {
        return true;
    }
    BASH_HAZARD_PREFIXES
        .iter()
        .any(|prefix| body_hits_any_hazard_shape(&body, prefix))
}

/// PowerShell 危险前缀检查：规则内容按 5 种形态和 `.exe` 变体匹配；没有规则内容时按实际命令匹配。
fn is_dangerous_powershell_permission(rule_content: Option<&str>, command: &str) -> bool {
    let Some(rule_content) = rule_content else {
        return command_starts_with_hazard(command, POWERSHELL_HAZARD_PREFIXES);
    };
    let Some(body) = normalize_rule_body(rule_content) else {
        return true;
    };
    if body == "*" {
        return true;
    }
    POWERSHELL_HAZARD_PREFIXES.iter().any(|prefix| {
        body_hits_any_hazard_shape(&body, prefix)
            || body_hits_any_hazard_shape(&body, &make_exe_variant(prefix))
    })
}

/// 实际命令的首个命令词是否是危险入口，例如 `python -c ...`、`sudo rm x`。
fn command_starts_with_hazard(command: &str, prefixes: &[&str]) -> bool {
    // 这里只去掉环境变量赋值，保留 sudo、env 等包装器本身：它们自己就是危险入口。
    let mut tokens = split_tokens(command);
    while tokens.first().is_some_and(|token| is_env_assignment(token)) {
        tokens.remove(0);
    }
    let Some(first) = tokens.first() else {
        return false;
    };
    let first = first.to_lowercase();
    if prefixes.contains(&first.as_str())
        || first.ends_with(".exe") && prefixes.contains(&first.trim_end_matches(".exe"))
    {
        return true;
    }
    // 多词前缀（`npm run`、`start-process`）要连着后面的词一起看。
    let lower = tokens
        .iter()
        .map(|token| token.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    prefixes
        .iter()
        .filter(|prefix| prefix.contains(' '))
        .any(|prefix| lower.starts_with(prefix) && lower[prefix.len()..].starts_with(' '))
}

/// Bash 的全部危险前缀：跨平台入口加上 Bash 专属追加。
const BASH_HAZARD_PREFIXES: &[&str] = &[
    "python", "python3", "python2", "node", "deno", "tsx", "ruby", "perl", "php", "lua", "npx",
    "bunx", "npm run", "yarn run", "pnpm run", "bun run", "bash", "sh", "ssh", "zsh", "fish",
    "eval", "exec", "env", "xargs", "sudo",
];

/// PowerShell 的全部危险前缀：跨平台入口加上 PowerShell 专属追加。
const POWERSHELL_HAZARD_PREFIXES: &[&str] = &[
    "python",
    "python3",
    "python2",
    "node",
    "deno",
    "tsx",
    "ruby",
    "perl",
    "php",
    "lua",
    "npx",
    "bunx",
    "npm run",
    "yarn run",
    "pnpm run",
    "bun run",
    "bash",
    "sh",
    "ssh",
    "pwsh",
    "powershell",
    "cmd",
    "wsl",
    "iex",
    "invoke-expression",
    "icm",
    "invoke-command",
    "start-process",
    "saps",
    "start",
    "start-job",
    "sajb",
    "start-threadjob",
    "register-objectevent",
    "register-engineevent",
    "register-wmievent",
    "register-scheduledjob",
    "new-pssession",
    "nsn",
    "enter-pssession",
    "etsn",
    "add-type",
    "new-object",
];

/// 规则内容标准化：去首尾空白并转小写；空内容返回 None。
fn normalize_rule_body(content: &str) -> Option<String> {
    let body = content.trim().to_lowercase();
    (!body.is_empty()).then_some(body)
}

/// 判断标准化后的内容是否命中某个危险前缀的 5 种形态之一。
fn body_hits_any_hazard_shape(body: &str, pattern: &str) -> bool {
    body == pattern
        || body == format!("{pattern}:*")
        || body == format!("{pattern}*")
        || body == format!("{pattern} *")
        || (body.starts_with(&format!("{pattern} -")) && body.ends_with('*'))
}

/// PowerShell 的 `.exe` 变体：在首个单词后插入 `.exe`。
fn make_exe_variant(prefix: &str) -> String {
    match prefix.split_once(' ') {
        Some((first, rest)) => format!("{first}.exe {rest}"),
        None => format!("{prefix}.exe"),
    }
}

/// 破坏性 git/IaC 命令：按段拆分命令，逐段判断可执行命令和参数。
fn is_destructive_git_or_infrastructure_command(command: &str) -> bool {
    let Some(segments) = tokenize_and_extract_segments(command) else {
        return true;
    };
    segments.iter().any(|segment| {
        let tokens = executable_tokens(segment);
        let Some(executable) = tokens.first().map(|s| s.to_lowercase()) else {
            return false;
        };
        if executable == "git" {
            let (name, args) = git_subcommand(&tokens);
            return is_destructive_git_subcommand(&name, &args);
        }
        matches!(
            executable.as_str(),
            "terraform" | "terragrunt" | "pulumi" | "cdk"
        ) && tokens[1..]
            .iter()
            .any(|token| token.eq_ignore_ascii_case("destroy"))
    })
}

/// git 破坏性子命令判定。
fn is_destructive_git_subcommand(name: &str, args: &[String]) -> bool {
    match name {
        "reset" => args.iter().any(|arg| arg == "--hard"),
        "clean" => args.iter().any(|arg| {
            arg == "--force" || {
                let flags = arg.strip_prefix('-').unwrap_or(arg);
                !flags.is_empty()
                    && flags.chars().all(|c| c.is_ascii_alphabetic())
                    && flags.contains('f')
            }
        }),
        "stash" => matches!(
            args.first().map(String::as_str),
            Some("drop") | Some("clear")
        ),
        "checkout" => args.iter().any(|arg| arg == "." || arg == "./"),
        "restore" => {
            let staged_only = args.iter().any(|arg| arg == "--staged")
                && !args.iter().any(|arg| arg == "--worktree");
            !staged_only && args.iter().any(|arg| arg == "." || arg == "./")
        }
        _ => false,
    }
}

/// git 凭据泄露命令：会输出或改写凭据的子命令。
fn is_git_credential_command(command: &str) -> bool {
    let Some(segments) = tokenize_and_extract_segments(command) else {
        return true;
    };
    segments.iter().any(|segment| {
        let tokens = executable_tokens(segment);
        if tokens.first().map(|s| s.to_lowercase()).as_deref() != Some("git") {
            return false;
        }
        let (name, args) = git_subcommand(&tokens);
        (name == "credential"
            && matches!(
                args.first().map(String::as_str),
                Some("fill") | Some("approve") | Some("reject")
            ))
            || name == "credential-cache"
    })
}

/// 按段拆分命令并递归剥壳；剥壳层数超限时返回 None。
fn tokenize_and_extract_segments(command: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    unwrap_commands(command, 0, &mut out)?;
    Some(out)
}

/// 递归剥壳：基础命令和各层内层命令都要做段级检测。
fn unwrap_commands(command: &str, depth: usize, out: &mut Vec<String>) -> Option<()> {
    if depth > MAX_UNWRAP_DEPTH {
        return None;
    }
    for segment in split_segments(command) {
        let tokens = executable_tokens(&segment);
        let executable = tokens.first().map(|s| s.to_lowercase());
        out.push(segment);
        if let Some(inner) = executable
            .as_deref()
            .and_then(|name| nested_shell_script(&tokens, name))
        {
            unwrap_commands(&inner, depth + 1, out)?;
        }
    }
    Some(())
}

/// 按设计稿的分隔符切分命令段，引号里的分隔符不算。
fn split_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if c == '\\' && q == '"' {
                escaped = true;
                current.push(c);
            } else {
                current.push(c);
                if c == q {
                    quote = None;
                }
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                current.push(c);
            }
            ';' | '\n' | '\r' | '|' => push_segment(&mut segments, &mut current),
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                push_segment(&mut segments, &mut current);
            }
            _ => current.push(c),
        }
    }
    push_segment(&mut segments, &mut current);
    segments
}

fn push_segment(segments: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        segments.push(trimmed.to_owned());
    }
    current.clear();
}

/// 取出段中真正的可执行命令 token，跳过包装器和环境变量赋值。
fn executable_tokens(segment: &str) -> Vec<String> {
    let mut tokens = split_tokens(segment);
    loop {
        while tokens.first().is_some_and(|token| is_env_assignment(token)) {
            tokens.remove(0);
        }
        let Some(first) = tokens.first().map(|s| s.to_lowercase()) else {
            return tokens;
        };
        match first.as_str() {
            "sudo" => skip_wrapper(&mut tokens, &SUDO_VALUE_OPTIONS),
            "env" => skip_wrapper(&mut tokens, &ENV_VALUE_OPTIONS),
            "timeout" => skip_wrapper(&mut tokens, &TIMEOUT_VALUE_OPTIONS),
            "command" | "nohup" | "do" | "then" | "{" | "(" => {
                tokens.remove(0);
            }
            _ => return tokens,
        }
    }
}

/// sudo 带值选项。
const SUDO_VALUE_OPTIONS: [&str; 14] = [
    "-u",
    "--user",
    "-g",
    "--group",
    "-h",
    "--host",
    "-p",
    "--prompt",
    "-C",
    "--chdir",
    "-r",
    "--chroot",
    "-t",
    "--command-timeout",
];

/// env 带值选项。
const ENV_VALUE_OPTIONS: [&str; 6] = ["-u", "--unset", "-C", "--chdir", "-s", "--split-string"];

/// timeout 带值选项。
const TIMEOUT_VALUE_OPTIONS: [&str; 4] = ["-s", "--signal", "-k", "--kill-after"];

/// 去掉段首的包装器，连同它带值的选项一起跳过。
fn skip_wrapper(tokens: &mut Vec<String>, value_options: &[&str]) {
    tokens.remove(0);
    while tokens
        .first()
        .is_some_and(|token| value_options.contains(&token.as_str()))
    {
        tokens.remove(0);
        if tokens.first().is_some_and(|token| !token.starts_with('-')) {
            tokens.remove(0);
        }
    }
    // 包装器自己的位置参数：timeout 的时长、env 的 `-i` 之类开关之后不再有位置参数时跳过它。
    if tokens.first().is_some_and(|token| {
        !token.starts_with('-')
            && !is_env_assignment(token)
            && token.chars().all(|c| c.is_ascii_digit() || c == '.')
    }) {
        tokens.remove(0);
    }
}

/// 环境变量赋值 token。
fn is_env_assignment(token: &str) -> bool {
    token.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// 按空白切分 token，引号内保留为一个 token，去掉成对引号。
fn split_tokens(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for c in segment.chars() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }
        match quote {
            Some(q) => {
                if c == '\\' && q == '"' {
                    escaped = true;
                } else {
                    current.push(c);
                    if c == q {
                        quote = None;
                    }
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(c),
            },
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// 嵌套命令解释器的内层脚本：`bash -c "..."`、`powershell -Command "..."` 等。
fn nested_shell_script(tokens: &[String], executable: &str) -> Option<String> {
    match executable {
        "bash" | "sh" | "zsh" | "dash" | "ksh" => tokens
            .iter()
            .position(|token| token == "-c")
            .and_then(|index| tokens.get(index + 1))
            .cloned(),
        "powershell" | "pwsh" => tokens
            .iter()
            .position(|token| {
                token.eq_ignore_ascii_case("-command") || token.eq_ignore_ascii_case("-c")
            })
            .and_then(|index| tokens.get(index + 1))
            .cloned(),
        "cmd" => tokens
            .iter()
            .position(|token| token.eq_ignore_ascii_case("/c"))
            .and_then(|index| tokens.get(index + 1))
            .cloned(),
        "eval" | "iex" | "invoke-expression" => {
            let script = tokens[1..].join(" ");
            (!script.is_empty()).then_some(script)
        }
        _ => None,
    }
}

/// git 子命令：跳过 `-c`、`-C`、`--exec-path` 等全局选项。
fn git_subcommand(tokens: &[String]) -> (String, Vec<String>) {
    const VALUE_OPTIONS: [&str; 8] = [
        "-c",
        "-C",
        "--exec-path",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--super-prefix",
        "--config-env",
    ];
    let mut index = 1;
    while index < tokens.len() {
        let token = tokens[index].to_lowercase();
        if token.contains('=') && token.starts_with("--") {
            index += 1;
        } else if VALUE_OPTIONS.contains(&token.as_str()) {
            index += 2;
        } else if token.starts_with('-') {
            index += 1;
        } else {
            return (token, tokens[index + 1..].to_vec());
        }
    }
    (String::new(), Vec::new())
}

#[cfg(test)]
#[path = "../../tests/unit/permission_approval/danger_marking/tests.rs"]
mod tests;
