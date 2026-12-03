//! 命令语法分析：用 tree-sitter 把命令解析成语法树，按语法树拆分命令，并识别命令位置的 cmd 调用（含多层嵌套）。
use super::preprocess_permission_command::CommandShell;
use tree_sitter::{Language, Node, Parser};

/// 嵌套分析的最大层数，防止构造出来的命令无限递归。
const MAX_NESTING_DEPTH: usize = 8;

fn language(shell: CommandShell) -> Language {
    match shell {
        CommandShell::Bash => tree_sitter_bash::LANGUAGE.into(),
        CommandShell::PowerShell => tree_sitter_powershell::LANGUAGE.into(),
    }
}

// 解析命令；语法包不可用时返回 None，调用方改用按分隔符拆分的办法。
fn parse(command: &str, shell: CommandShell) -> Option<tree_sitter::Tree> {
    let mut parser = Parser::new();
    parser.set_language(&language(shell)).ok()?;
    parser.parse(command, None)
}

// 取出命令节点的名字：Bash 里字段名是 name，PowerShell 里字段名是 command_name。
fn command_name<'a>(node: Node<'a>) -> Option<Node<'a>> {
    let name = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("command_name"))?;
    // Bash 的名字外面包了一层 command_name，里面的 word 才是文字。
    let inner = name.named_child(0).filter(|child| child.kind() == "word");
    Some(inner.unwrap_or(name))
}

// 去掉参数两端的引号，得到里面的文字。
fn unquote(text: &str) -> String {
    let trimmed = text.trim();
    for quote in ['"', '\''] {
        if trimmed.len() >= 2 && trimmed.starts_with(quote) && trimmed.ends_with(quote) {
            return trimmed[1..trimmed.len() - 1].to_owned();
        }
    }
    trimmed.to_owned()
}

// 按语法树收集所有会被执行的命令节点（包括子 shell 和命令替换里的命令）。
fn collect_commands<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>) {
    if node.is_error() || node.is_missing() {
        return;
    }
    if node.kind() == "command" {
        out.push(node);
    }
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            collect_commands(cursor.node(), out);
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

/// 按语法树把一条命令拆成一条条会被执行的命令。语法分析失败时返回 None。
pub fn split_by_syntax(command: &str, shell: CommandShell) -> Option<Vec<String>> {
    let tree = parse(command, shell)?;
    let mut nodes = Vec::new();
    collect_commands(tree.root_node(), &mut nodes);
    let mut parts = Vec::new();
    for node in nodes {
        parts.push(unquote(node.utf8_text(command.as_bytes()).ok()?));
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts)
}

// 判断一个命令节点是不是嵌套的命令解释器；是的话返回它要执行的命令文字和对应的 shell。
fn nested_command(node: Node<'_>, source: &str) -> Option<(String, CommandShell)> {
    let name = command_name(node)?
        .utf8_text(source.as_bytes())
        .ok()?
        .to_owned();
    let lower = name.to_ascii_lowercase();
    let args = argument_texts(node, source);
    // bash / sh 系列：-c 后面是要执行的命令。
    if matches!(lower.as_str(), "bash" | "sh" | "dash" | "zsh" | "ksh") {
        let index = args.iter().position(|arg| arg == "-c")?;
        let script = args.get(index + 1)?.clone();
        return Some((script, CommandShell::Bash));
    }
    // PowerShell：-Command、-c 或 -File 后面是要执行的内容。
    if matches!(lower.as_str(), "powershell" | "pwsh") {
        let script = args
            .iter()
            .position(|arg| {
                let arg = arg.to_ascii_lowercase();
                arg == "-command" || arg == "-c" || arg == "-file"
            })
            .and_then(|index| args.get(index + 1))?
            .clone();
        return Some((script, CommandShell::PowerShell));
    }
    // eval、iex、Invoke-Expression：把后面的参数拼起来执行。
    if matches!(lower.as_str(), "eval" | "iex" | "invoke-expression") {
        // 参数列表里不包含命令名本身，所以整个拼起来就是要执行的内容。
        let script = args.join(" ");
        if script.is_empty() {
            return None;
        }
        let nested_shell = if matches!(lower.as_str(), "eval") {
            CommandShell::Bash
        } else {
            CommandShell::PowerShell
        };
        return Some((script, nested_shell));
    }
    None
}

// 取出命令节点的所有参数文字。Bash 的参数是直接的子节点，PowerShell 的参数包在 command_elements 里。
fn argument_texts(node: Node<'_>, source: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let texts: Vec<String> = match child.kind() {
            "command_name" | "variable_assignment" => continue,
            "command_elements" => {
                let mut inner = child.walk();
                child
                    .children(&mut inner)
                    .filter(|arg| arg.kind() != "command_argument_sep")
                    .filter_map(|arg| arg.utf8_text(source.as_bytes()).ok())
                    .map(str::to_owned)
                    .collect()
            }
            _ => child
                .utf8_text(source.as_bytes())
                .ok()
                .map(str::to_owned)
                .into_iter()
                .collect(),
        };
        args.try_reserve(texts.len()).ok();
        args.extend(
            texts
                .into_iter()
                .map(|text| unquote(&text.replace('\n', " "))),
        );
    }
    args
}

fn invokes_cmd_inner(command: &str, shell: CommandShell, depth: usize) -> bool {
    if depth > MAX_NESTING_DEPTH {
        return false;
    }
    let Some(tree) = parse(command, shell) else {
        // 语法分析不可用时退回到看第一个单词的办法。
        return command.split_whitespace().next().is_some_and(|first| {
            first.eq_ignore_ascii_case("cmd") || first.eq_ignore_ascii_case("cmd.exe")
        });
    };
    let mut nodes = Vec::new();
    collect_commands(tree.root_node(), &mut nodes);
    nodes.into_iter().any(|node| {
        let source = command.as_bytes();
        let name = command_name(node).and_then(|n| n.utf8_text(source).ok());
        match name.map(|n| n.to_ascii_lowercase()).as_deref() {
            // 命令位置的 cmd 或 cmd.exe 就是真正在调用 cmd。
            Some("cmd") | Some("cmd.exe") => true,
            // 嵌套的命令解释器：取出它要执行的命令，按对应语法继续分析。
            _ => nested_command(node, command).is_some_and(|(script, nested_shell)| {
                invokes_cmd_inner(&script, nested_shell, depth + 1)
            }),
        }
    })
}

/// 判断一条命令里是否有真正在执行的 cmd 调用。引号文字里的 cmd 不算。
pub fn invokes_cmd(command: &str, shell: CommandShell) -> bool {
    invokes_cmd_inner(command, shell, 0)
}
