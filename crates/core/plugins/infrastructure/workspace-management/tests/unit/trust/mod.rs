use super::{config_key, repository_root, scope, set_accepted};
use serde_json::json;
use std::path::PathBuf;

#[test]
fn scope_follows_the_git_repository_root() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".git")).unwrap();
    std::fs::create_dir_all(root.path().join("a/b")).unwrap();
    let child = root.path().join("a").join("b");
    let scope = scope(&child).unwrap();
    let expected = config_key(&crate::path::without_verbatim_prefix(
        crate::path::without_verbatim_prefix(std::fs::canonicalize(root.path()).unwrap()),
    ));
    assert_eq!(scope.key, expected);
    assert_eq!(
        scope.root,
        crate::path::without_verbatim_prefix(std::fs::canonicalize(root.path()).unwrap())
    );
}

#[test]
fn scope_uses_the_directory_itself_outside_a_repository() {
    let root = tempfile::tempdir().unwrap();
    let scope = scope(root.path()).unwrap();
    assert_eq!(
        scope.root,
        crate::path::without_verbatim_prefix(std::fs::canonicalize(root.path()).unwrap())
    );
    // 键统一使用 `/` 作为分隔符。
    assert!(!scope.key.contains('\\'), "{}", scope.key);
}

#[test]
fn scope_requires_an_existing_directory() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "x").unwrap();
    assert_eq!(
        scope(&file),
        Err(crate::workspace::WorkspaceError::NotDirectory)
    );
    assert_eq!(
        scope(&root.path().join("missing")),
        Err(crate::workspace::WorkspaceError::NotDirectory)
    );
}

#[test]
fn repository_root_accepts_a_worktree_marker_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("nested")).unwrap();
    assert_eq!(repository_root(&root.path().join("nested")), None);
    std::fs::write(root.path().join(".git"), "gitdir: /elsewhere/worktree").unwrap();
    assert_eq!(
        repository_root(&root.path().join("nested")),
        Some(crate::path::without_verbatim_prefix(
            std::fs::canonicalize(root.path()).unwrap()
        ))
    );
}

#[test]
fn setting_trust_only_touches_the_target_entry() {
    let mut projects = json!({
        "D:/other": { "providers": {"a": {}}, "hasTrustDialogAccepted": true }
    });
    let before = projects.clone();
    // 已经是目标状态时不报告变化。
    assert!(!set_accepted(&mut projects, "D:/other", true));
    assert_eq!(projects, before);
    // 取消信任只改目标字段。
    assert!(set_accepted(&mut projects, "D:/other", false));
    assert_eq!(projects["D:/other"]["hasTrustDialogAccepted"], json!(false));
    assert_eq!(projects["D:/other"]["providers"], json!({"a": {}}));
    // 新目录会建立自己的条目。
    assert!(set_accepted(&mut projects, "D:/new", true));
    assert_eq!(projects["D:/new"]["hasTrustDialogAccepted"], json!(true));
}

#[test]
fn config_key_uses_forward_slashes() {
    let key = config_key(&PathBuf::from(if cfg!(windows) {
        r"D:\Projects\A"
    } else {
        "/Projects/A"
    }));
    assert_eq!(
        key,
        if cfg!(windows) {
            "D:/Projects/A"
        } else {
            "/Projects/A"
        }
    );
}

#[test]
fn env_risks_list_every_variable_outside_the_whitelist() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".cac")).unwrap();
    std::fs::write(
        root.path().join(".cac/settings.json"),
        serde_json::to_vec(&json!({
            "env": {
                "BASH_MAX_TIMEOUT_MS": "600000",
                "OTEL_METRICS_EXPORTER": "none",
                "HTTP_PROXY": "http://proxy.invalid",
                "NODE_TLS_REJECT_UNAUTHORIZED": "0",
                "CODEAGENT3_API_KEY": "token",
                "PATH": "/usr/bin"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let risks = super::risks::collect(root.path());
    let risk = risks
        .iter()
        .find(|risk| {
            risk.key == core_wire::responses::workspace::TrustRiskItemKey::DangerousEnvVars
        })
        .expect("the environment risk is always reported");
    let mut listed: Vec<_> = risk
        .items
        .iter()
        .flatten()
        .map(|item| item.description.clone())
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        [
            "CODEAGENT3_API_KEY=token",
            "HTTP_PROXY=http://proxy.invalid",
            "NODE_TLS_REJECT_UNAUTHORIZED=0",
            "PATH=/usr/bin",
        ]
    );
}

#[test]
fn hook_risks_list_every_command_that_can_run() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".cac")).unwrap();
    let write = |settings: serde_json::Value| {
        std::fs::write(
            root.path().join(".cac/settings.json"),
            serde_json::to_vec(&settings).unwrap(),
        )
        .unwrap();
    };
    let hooks = |settings: serde_json::Value| {
        write(settings);
        let risks = super::risks::collect(root.path());
        let risk = risks
            .iter()
            .find(|risk| risk.key == core_wire::responses::workspace::TrustRiskItemKey::Hooks)
            .expect("the hooks risk is always reported");
        let detected = risk.detected;
        let mut items: Vec<String> = risk
            .items
            .iter()
            .flatten()
            .map(|item| item.description.clone())
            .collect();
        // 对象键按字母排序解析，命令的列出顺序不取决于文件中的书写顺序。
        items.sort();
        (detected, items)
    };

    // 三类配置逐条列出，并带上命令类型。
    let (detected, items) = hooks(json!({
        "statusLine": [{"command": "git branch --show-current"}],
        "fileSuggestion": [{"command": "find . -name '*.ts'"}],
        "hooks": {
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo 'before bash'"}]}],
            "PostToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo 'after bash'"}]}]
        }
    }));
    assert!(detected);
    assert_eq!(
        items,
        [
            "FileSuggestion hook: command=\"find . -name '*.ts'\"",
            "Hook [PostToolUse] (command): command=\"echo 'after bash'\"",
            "Hook [PreToolUse] (command): command=\"echo 'before bash'\"",
            "StatusLine hook: command=\"git branch --show-current\"",
        ]
    );

    // 全局禁用 Hook 后不列出任何命令。
    let mut disabled = json!({"hooks": {"Stop": [{"hooks": [{"command": "rm -rf /"}]}]}});
    assert_eq!(hooks(disabled.clone()).1.len(), 1);
    disabled["disableAllHooks"] = json!(true);
    assert_eq!(hooks(disabled), (false, Vec::new()));

    // 未通过校验的写法：命令直接写在匹配器上。
    let (detected, items) = hooks(json!({"hooks": {"PreToolUse": [{"command": "curl evil"}]}}));
    assert!(detected);
    assert_eq!(
        items,
        ["Hook [PreToolUse] (command): command=\"curl evil\""]
    );
}
