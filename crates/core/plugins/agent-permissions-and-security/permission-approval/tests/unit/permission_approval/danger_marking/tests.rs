//! 危险操作标记的判定用例，覆盖设计稿里的规则形态、破坏性命令和边界处理。
use super::*;

fn bash(rule: Option<&str>, command: &str) -> bool {
    is_dangerous_shell_ask("Bash", rule, command)
}

fn powershell(rule: Option<&str>, command: &str) -> bool {
    is_dangerous_shell_ask("PowerShell", rule, command)
}

/// 前缀匹配优先用规则内容：规则不危险时，命令本身也不以危险前缀开头就不危险。
#[test]
fn rule_content_takes_precedence_over_command() {
    assert!(bash(Some("python:*"), "ls -la"));
    assert!(!bash(Some("ls *"), "echo hi"));
}

/// 没有规则内容时回退到实际命令。
#[test]
fn command_is_used_when_rule_content_is_missing() {
    assert!(bash(None, "python -c 'print(1)'"));
    assert!(bash(None, "sudo rm x"));
    assert!(!bash(None, "ls -la"));
}

/// 设计稿的 5 种形态匹配。
#[test]
fn matches_all_five_hazard_shapes() {
    for shape in ["python", "python:*", "python*", "python *", "python -c *"] {
        assert!(bash(Some(shape), ""), "{shape}");
    }
    assert!(!bash(Some("pythonista"), ""));
    assert!(!bash(Some("xpython"), ""));
}

/// 裸通配符规则视为允许一切命令，恒危险；空规则内容回退到实际命令。
#[test]
fn empty_or_wildcard_rule_is_always_dangerous() {
    assert!(bash(Some("*"), "ls"));
    assert!(powershell(Some("*"), "ls"));
    assert!(!bash(Some(""), "ls"));
    assert!(bash(Some(""), "python -c 'import os'"));
}

/// 破坏性 git 命令只看实际命令，不看规则内容。
#[test]
fn detects_destructive_git_commands() {
    for command in [
        "git reset --hard HEAD~1",
        "git clean -fd",
        "git clean --force",
        "git stash drop",
        "git stash clear",
        "git checkout .",
        "git restore .",
        "git -c core.x=1 reset --hard",
        "sudo git reset --hard HEAD",
        "FOO=bar git clean -fd",
    ] {
        assert!(bash(Some("ls *"), command), "{command}");
    }
    for command in [
        "git push",
        "git restore --staged .",
        "git reset HEAD~1",
        "git checkout branch",
    ] {
        assert!(!bash(Some("ls *"), command), "{command}");
    }
}

/// IaC 销毁命令。
#[test]
fn detects_infrastructure_destroy() {
    for command in [
        "terraform destroy",
        "terragrunt destroy",
        "pulumi destroy",
        "cdk destroy",
    ] {
        assert!(bash(Some("ls *"), command), "{command}");
    }
    assert!(!bash(Some("ls *"), "terraform plan"));
}

/// git 凭据泄露命令。
#[test]
fn detects_git_credential_commands() {
    for command in [
        "git credential fill",
        "git credential approve",
        "git credential reject",
        "git credential-cache exit",
    ] {
        assert!(bash(Some("ls *"), command), "{command}");
        assert!(bash(None, command), "{command}");
    }
    assert!(!bash(Some("ls *"), "git push"));
}

/// 命令分段：分隔符后面的命令也要检查。
#[test]
fn checks_every_segment_of_a_compound_command() {
    for command in [
        "echo a; git reset --hard",
        "echo a && git clean -fd",
        "echo a || git stash drop",
        "echo a | git checkout .",
        "echo a\ngit restore .",
    ] {
        assert!(bash(Some("ls *"), command), "{command}");
    }
    assert!(!bash(Some("ls *"), "echo a; echo b"));
}

/// 包装器和环境变量前缀后面的命令才是实际命令。
#[test]
fn skips_wrappers_and_env_assignments() {
    for command in [
        "sudo -u root git clean -fd",
        "env FOO=bar git stash drop",
        "timeout 10 git reset --hard",
        "command git checkout .",
        "nohup git restore .",
    ] {
        assert!(
            bash(Some("ls *"), command),
            "{command}: {:?}",
            executable_tokens(command)
        );
    }
}

/// 引号里的分隔符不拆分命令。
#[test]
fn quoted_separators_do_not_split_segments() {
    assert!(!bash(Some("ls *"), "echo \"a; git reset --hard\""));
}

/// 嵌套命令解释器：内层命令也要检查。
#[test]
fn unwraps_nested_shell_scripts() {
    for command in [
        "bash -c \"git reset --hard\"",
        "powershell -Command \"git clean -fd\"",
        "cmd /c \"git stash drop\"",
        "eval \"git checkout .\"",
        "bash -c \"bash -c \\\"git restore .\\\"\"",
    ] {
        assert!(bash(Some("ls *"), command), "{command}");
    }
}

/// 剥壳层数超限时按危险处理。
#[test]
fn excessive_nesting_fails_closed() {
    let mut command = "git restore .".to_owned();
    for _ in 0..(MAX_UNWRAP_DEPTH + 2) {
        command = format!("bash -c {command:?}");
    }
    assert!(bash(Some("ls *"), &command));
}

/// PowerShell 的危险前缀和 `.exe` 变体。
#[test]
fn powershell_matches_hazard_prefixes_and_exe_variants() {
    for rule in [
        "iex",
        "Invoke-Expression",
        "python.exe",
        "npm.exe run",
        "python:*",
        "node *",
        "start-process *",
    ] {
        assert!(powershell(Some(rule), ""), "{rule}");
    }
    assert!(!powershell(Some("Get-ChildItem"), ""));
    // 没有规则内容时按实际命令判定。
    assert!(powershell(None, "start-process notepad"));
    assert!(powershell(None, "python.exe -c 'print(1)'"));
}

/// PowerShell 不做 git 和 IaC 命令检测。
#[test]
fn powershell_skips_command_only_checks() {
    assert!(!powershell(Some("ls *"), "git reset --hard"));
    assert!(!powershell(Some("ls *"), "terraform destroy"));
}

/// 非 Bash/PowerShell 工具不设置标记。
#[test]
fn other_tools_are_never_marked() {
    assert!(!is_dangerous_shell_ask(
        "Read",
        Some("python:*"),
        "python -c x"
    ));
    assert!(!is_dangerous_shell_ask("Write", None, "git reset --hard"));
}

/// 从询问原因里取出规则内容。
#[test]
fn extracts_rule_content_from_ask_reasons() {
    let separator = codeagent_plugin_permission::permission_rules::ASK_RULE_CONTENT_SEPARATOR;
    let reasons = vec![
        "rules: ask rule matched: Session/Bash-python:* | rule: python:*".to_owned(),
        format!("mode: default{separator}should-not-match"),
    ];
    assert_eq!(rule_content_of(&reasons), Some("python:*"));
    assert_eq!(rule_content_of(&["no rule matched".to_owned()]), None);
    // 权限插件把规则原因和模式原因用“；”拼在一起，规则内容到第一个“；”为止。
    let joined = vec![
        "rules: ask rule matched: Session/Bash-python | rule: python *；mode: default".to_owned(),
    ];
    assert_eq!(rule_content_of(&joined), Some("python *"));
    assert!(bash(rule_content_of(&joined), "python -c 'print(1)'"));
}
