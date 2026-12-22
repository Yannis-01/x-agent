//! 权限决策的行为测试：六种模式、系统白名单、路径安全和四层编排。
pub mod support;
use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::permission_rules::{PermissionRuleSource, RuleSpec};
use codeagent_plugin_permission::contracts::services::permission::{
    CordisGetPermissionMode, SessionPermissionModeService,
};
use codeagent_plugin_permission::{
    PermissionConfig,
    permission_evaluate::{
        EvaluatePermission,
        config::{PermissionSettings, ReadPermissionSettings, ReadSessionDirectory},
    },
    permission_modes::{AutoClassifier, AutoClassify},
    permission_rules::workspace_rule_scope,
};
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::session::events::SessionCreatedEvent;
use context_management_contracts::session::session::events::SessionCreatedPayload;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::permission_evaluate::*;

const WORKSPACE: &str = "/work/project";

fn config() -> PermissionConfig {
    PermissionConfig {
        default_working_directory: Some(std::path::PathBuf::from(WORKSPACE)),
        ..PermissionConfig::default()
    }
}

fn tool_rule(id: &str, name: &str, behavior: DecisionVote) -> RuleSpec {
    RuleSpec {
        id: id.into(),
        matcher_id: "tool_name_equals".into(),
        behavior,
        parameters: json!({ "name": name }),
        source: PermissionRuleSource::LocalSettings,
    }
}

thread_local! {
    static MOUNTED_CONFIG: std::cell::RefCell<Option<PermissionConfig>> = const { std::cell::RefCell::new(None) };
}

async fn decide(
    root: &cordis_plugin_sdk::Context,
    tool: &str,
    input: Value,
) -> Result<PermissionDecision, PermissionError> {
    let config = MOUNTED_CONFIG
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(config);
    evaluate_request(root, config, request(tool, input)).await
}

fn code(result: &Result<PermissionDecision, PermissionError>) -> &'static str {
    match result {
        Ok(PermissionDecision::Allow { .. }) => "allow",
        Ok(PermissionDecision::Deny { .. }) => "deny",
        Ok(PermissionDecision::Ask(_)) => "ask",
        Err(_) => "error",
    }
}

fn denial_code(result: &Result<PermissionDecision, PermissionError>) -> Option<String> {
    match result {
        Ok(PermissionDecision::Deny { code, .. }) => code.clone(),
        _ => None,
    }
}

async fn mounted(
    config: PermissionConfig,
) -> (cordis_plugin_sdk::Runtime, cordis_plugin_sdk::FiberHandle) {
    let runtime = runtime();
    MOUNTED_CONFIG.with(|slot| *slot.borrow_mut() = Some(config.clone()));
    let handle = mount_permission_with(&runtime.context(), config).await;
    add_rules(
        &runtime.context(),
        WORKSPACE,
        vec![
            tool_rule("deny", "deny-tool", DecisionVote::Deny),
            tool_rule("allow", "allow-tool", DecisionVote::Allow),
        ],
    )
    .await;
    (runtime, handle)
}

const MODES: [&str; 6] = [
    "default",
    "plan",
    "acceptEdits",
    "bypassPermissions",
    "dontAsk",
    "auto",
];

/// SDV for the six modes against every rule result.
/// # Brief
/// Deny and Allow pass through every mode; Ask is decided by each mode. A read-only call without a
/// target path is not a file operation and is allowed in every mode, including dontAsk.
#[tokio::test]
async fn sdv_mode_decision_matrix() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    let environment = mount_environment(&root).await;
    for mode in MODES {
        set_mode(&root, mode).await;
        assert_eq!(
            code(&decide(&root, "deny-tool", json!({})).await),
            "deny",
            "{mode} deny"
        );
        assert_eq!(
            code(&decide(&root, "allow-tool", json!({})).await),
            "allow",
            "{mode} allow"
        );
    }
    let inside_write = json!({ "isReadOnly": false, "resolvedFilePath": "/work/project/a.txt" });
    let inside_read = json!({ "isReadOnly": true, "resolvedFilePath": "/work/project/a.txt" });
    let read_only = json!({ "isReadOnly": true });
    let cases: [(&str, Value, &str); 9] = [
        ("default", inside_read, "allow"),
        ("default", read_only.clone(), "allow"),
        ("default", inside_write.clone(), "ask"),
        ("plan", read_only.clone(), "allow"),
        ("plan", json!({ "isReadOnly": false }), "deny"),
        ("acceptEdits", inside_write, "allow"),
        ("bypassPermissions", read_only.clone(), "allow"),
        ("dontAsk", read_only.clone(), "allow"),
        ("auto", json!({ "isReadOnly": false }), "ask"),
    ];
    let outside_read = json!({ "isReadOnly": true, "resolvedFilePath": "/outside/a.txt" });
    set_mode(&root, "default").await;
    assert_eq!(code(&decide(&root, "ask-tool", outside_read).await), "ask");
    for (mode, input, expected) in cases {
        set_mode(&root, mode).await;
        assert_eq!(
            code(&decide(&root, "ask-tool", input).await),
            expected,
            "{mode}"
        );
    }
    // 没有目标路径的只读调用不是文件操作：六种模式下一律允许，不进入模式判断。
    for mode in MODES {
        set_mode(&root, mode).await;
        assert_eq!(
            code(&decide(&root, "ask-tool", read_only.clone()).await),
            "allow",
            "{mode} read-only without a path"
        );
    }
    // 显式的拒绝规则优先于无路径只读放行：没有路径不等于规则失效。
    for mode in MODES {
        set_mode(&root, mode).await;
        assert_eq!(
            code(&decide(&root, "deny-tool", read_only.clone()).await),
            "deny",
            "{mode} deny without a path"
        );
    }
    plugin.dispose().await.unwrap();
    environment.dispose().await.unwrap();
}

/// SDV for the permission mode given at session creation.
/// # Brief
/// Without any explicit selection, a `permission_mode` of plan in the session/created parameters makes
/// the session decide like plan: read-only operations are allowed and writes are denied.
#[tokio::test]
async fn sdv_mode_from_session_creation_decides() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    let mut params = std::collections::BTreeMap::new();
    params.insert("permission_mode".to_owned(), json!("plan"));
    root.emit::<SessionCreatedEvent>(
        EventEnvelope::new(
            "00000000-0000-7000-8000-000000000000",
            "test",
            "1970-01-01T00:00:00.000Z",
            SessionCreatedPayload {
                cwd: WORKSPACE.into(),
                params,
                parent_session_id: None,
                parent_type: Default::default(),
            },
        )
        .with_session_id("s"),
    )
    .unwrap();

    let read_only = json!({ "isReadOnly": true });
    let write = json!({ "isReadOnly": false });
    assert_eq!(code(&decide(&root, "ask-tool", read_only).await), "allow");
    assert_eq!(code(&decide(&root, "ask-tool", write).await), "deny");
    plugin.dispose().await.unwrap();
}

/// 没有转录的静默 fork 子会话：首次权限判断继承父会话模式且不写会话元数据，Write 因此放行。
#[tokio::test]
async fn a_silent_fork_allows_write_without_metadata_persistence() {
    use codeagent_plugin_permission::permission_evaluate::config::StoreSessionPermissionMode;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct FailingModeStore {
        saves: AtomicUsize,
    }
    impl StoreSessionPermissionMode for FailingModeStore {
        fn load_permission_mode(&self, _: &str) -> PermissionFuture<'_, Option<String>> {
            Box::pin(async { Ok(None) })
        }
        fn save_permission_mode(&self, _: &str, _: &str) -> PermissionFuture<'_, ()> {
            Box::pin(async move {
                self.saves.fetch_add(1, Ordering::SeqCst);
                Err(PermissionError::StoreFailure(
                    "transcript backend unavailable".into(),
                ))
            })
        }
    }

    let runtime = runtime();
    let root = runtime.context();
    let environment = mount_environment(&root).await;
    let store = Arc::new(FailingModeStore::default());
    let permission_config = PermissionConfig {
        default_working_directory: Some(std::path::PathBuf::from(WORKSPACE)),
        mode_store: Some(store.clone()),
        ..config()
    };
    let plugin = mount_permission_with(&root, permission_config.clone()).await;
    let mut params = std::collections::BTreeMap::new();
    params.insert("disablePersistence".to_owned(), json!(true));
    params.insert("permission_mode".to_owned(), json!("bypassPermissions"));
    root.emit::<SessionCreatedEvent>(
        EventEnvelope::new(
            "00000000-0000-7000-8000-000000000000",
            "test",
            "1970-01-01T00:00:00.000Z",
            SessionCreatedPayload {
                cwd: WORKSPACE.into(),
                params,
                parent_session_id: None,
                parent_type: Default::default(),
            },
        )
        .with_session_id("s"),
    )
    .unwrap();

    let write = json!({ "isReadOnly": false, "resolvedFilePath": "/work/project/a.txt" });
    let result = evaluate_request(&root, permission_config, request("Write", write)).await;
    assert_eq!(code(&result), "allow");
    assert_eq!(
        store.saves.load(Ordering::SeqCst),
        0,
        "an in-memory session never persists its permission mode"
    );
    plugin.dispose().await.unwrap();
    environment.dispose().await.unwrap();
}
/// SDV for the auto mode without a classifier.
/// # Brief
/// Without a classifier, read-only operations are allowed and writes are handed to the user.
#[tokio::test]
async fn sdv_mode_auto_unavailable() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    set_mode(&root, "auto").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", json!({ "isReadOnly": true })).await),
        "allow"
    );
    assert_eq!(
        code(&decide(&root, "ask-tool", json!({ "isReadOnly": false })).await),
        "ask"
    );
    let details = decide(&root, "ask-tool", json!({ "isReadOnly": false }))
        .await
        .unwrap();
    let PermissionDecision::Ask(details) = details else {
        panic!("a write operation without a classifier must be handed to the user")
    };
    assert!(
        details
            .reasons
            .iter()
            .any(|r| r.contains("classifier unavailable: asking the user")),
        "{:?}",
        details.reasons
    );
    plugin.dispose().await.unwrap();
}

/// SDV for the auto mode without a classifier in a non-interactive launch.
/// # Brief
/// Without a classifier and without an interactive caller, writes are denied with the
/// `auto_classifier_no_verdict` code.
#[tokio::test]
async fn sdv_mode_auto_unavailable_non_interactive() {
    let runtime = runtime();
    let root = runtime.context();
    mount_launch_mode(&root, core_runtime_services::LaunchMode::NonInteractiveCli).await;
    MOUNTED_CONFIG.with(|slot| *slot.borrow_mut() = Some(config()));
    let plugin = mount_permission_with(&root, config()).await;
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule("deny", "deny-tool", DecisionVote::Deny)],
    )
    .await;
    set_mode(&root, "auto").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", json!({ "isReadOnly": true })).await),
        "allow"
    );
    let written = decide(&root, "ask-tool", json!({ "isReadOnly": false })).await;
    assert_eq!(code(&written), "deny");
    assert_eq!(
        denial_code(&written).as_deref(),
        Some("auto_classifier_no_verdict")
    );
    plugin.dispose().await.unwrap();
}

struct Scripted(AutoClassify, Mutex<usize>);
impl AutoClassifier for Scripted {
    fn classify<'a>(&'a self, _: &'a Evaluation) -> PermissionFuture<'a, AutoClassify> {
        Box::pin(async move {
            if let Ok(mut calls) = self.1.lock() {
                *calls += 1;
            }
            Ok(self.0)
        })
    }
}

fn with_classifier(classifier: AutoClassify) -> (PermissionConfig, Arc<Scripted>) {
    let scripted = Arc::new(Scripted(classifier, Mutex::new(0)));
    let config = PermissionConfig {
        auto_classifier: Some(scripted.clone() as Arc<dyn AutoClassifier>),
        ..config()
    };
    (config, scripted)
}

/// SDV for the auto mode denial threshold.
/// # Brief
/// After three consecutive classifier denials the result becomes Ask.
#[tokio::test]
async fn sdv_mode_denial_threshold() {
    let (config, _) = with_classifier(AutoClassify::Deny);
    let (runtime, plugin) = mounted(config).await;
    let root = runtime.context();
    set_mode(&root, "auto").await;
    let write = json!({ "isReadOnly": false });
    assert_eq!(
        code(&decide(&root, "ask-tool", write.clone()).await),
        "deny"
    );
    assert_eq!(
        code(&decide(&root, "ask-tool", write.clone()).await),
        "deny"
    );
    let third = decide(&root, "ask-tool", write.clone()).await.unwrap();
    assert_eq!(code(&Ok(third.clone())), "ask");
    assert!(
        matches!(third, PermissionDecision::Ask(details) if details.reasons.iter().any(|r| r.contains("denial limit")))
    );
    plugin.dispose().await.unwrap();
}

/// SDV for the classifier's own decisions.
/// # Brief
/// Allow and Ask from the classifier are returned as given.
#[tokio::test]
async fn sdv_mode_auto_classifier_decisions() {
    for (classify, expected) in [(AutoClassify::Allow, "allow"), (AutoClassify::Ask, "ask")] {
        let (config, scripted) = with_classifier(classify);
        let (runtime, plugin) = mounted(config).await;
        let root = runtime.context();
        set_mode(&root, "auto").await;
        assert_eq!(
            code(&decide(&root, "ask-tool", json!({ "isReadOnly": false })).await),
            expected
        );
        assert_eq!(*scripted.1.lock().unwrap(), 1);
        plugin.dispose().await.unwrap();
    }
}

/// SDV for stripping dangerous allow rules in auto mode.
/// # Brief
/// A python allow rule applies in default mode and is ignored while in auto mode.
#[tokio::test]
async fn sdv_mode_auto_strip_rules() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    let python = RuleSpec {
        id: "python".into(),
        matcher_id: "command_content".into(),
        behavior: DecisionVote::Allow,
        parameters: json!({ "tool": "Bash", "pattern": "python *" }),
        source: PermissionRuleSource::LocalSettings,
    };
    add_rules(&root, WORKSPACE, vec![python]).await;
    let command = json!({ "command": "python script.py", "isReadOnly": false });
    assert_eq!(code(&decide(&root, "Bash", command.clone()).await), "allow");
    set_mode(&root, "auto").await;
    assert_eq!(code(&decide(&root, "Bash", command.clone()).await), "ask");
    set_mode(&root, "default").await;
    assert_eq!(code(&decide(&root, "Bash", command.clone()).await), "allow");
    plugin.dispose().await.unwrap();
}

struct Paths(SessionPaths);
impl ReadSessionDirectory for Paths {
    fn read_session_directory(&self, _: &str) -> PermissionFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async move { Ok(self.0.working_directory.clone()) })
    }
}

fn whitelist_config(
    directory: Option<std::path::PathBuf>,
    home: &std::path::Path,
    read_write_paths: Vec<std::path::PathBuf>,
    read_only_paths: Vec<std::path::PathBuf>,
) -> PermissionConfig {
    PermissionConfig {
        session_directory_reader: directory.map(|directory| Arc::new(Paths(SessionPaths { working_directory: Some(directory), ..SessionPaths::default() })) as Arc<dyn ReadSessionDirectory>),
        whitelist_directories: codeagent_plugin_permission::permission_evaluate::check_system_permission_whitelist::SystemWhitelistDirectories {
            config_home: Some(home.to_path_buf()),
            bundled_skills: Some(home.join("skills")),
            read_write_paths,
            read_only_paths,
        },
        ..config()
    }
}

/// SDV for every system whitelist entry.
/// # Brief
/// Reads are allowed by all twelve entries; writes only by the five read-write entries.
#[tokio::test]
async fn sdv_whitelist_entries() {
    let base = std::path::PathBuf::from("/work/project");
    let read_write_paths = vec![
        base.join("plan.md"),
        base.join("scratch"),
        base.join("agent-memory.md"),
        base.join("auto-memory.md"),
    ];
    let read_only_paths = vec![
        base.join("memory"),
        base.join("tool-results"),
        base.join("tmp"),
    ];
    let home = base.join("home");
    let cfg = whitelist_config(Some(base.clone()), &home, read_write_paths, read_only_paths);
    let (runtime, plugin) = mounted(cfg).await;
    let root = runtime.context();
    let read_write = [
        "/work/project/plan.md",
        "/work/project/scratch/note.txt",
        "/work/project/agent-memory.md",
        "/work/project/auto-memory.md",
        "/work/project/.cac/launch.json",
    ];
    let read_only = [
        "/work/project/memory/summary.md",
        "/work/project/.cac/settings.json",
        "/work/project/tool-results/out.txt",
        "/work/project/tmp/cache.bin",
        "/work/project/home/tasks/t.json",
        "/work/project/home/teams/a.json",
        "/work/project/home/skills/skill.md",
    ];
    for path in read_write {
        for read in [true, false] {
            let input = json!({ "isReadOnly": read, "resolvedFilePath": path });
            assert_eq!(
                code(&decide(&root, "deny-tool", input.clone()).await),
                "allow",
                "{path} read={read}"
            );
        }
    }
    for path in read_only {
        let input = json!({ "isReadOnly": true, "resolvedFilePath": path });
        assert_eq!(
            code(&decide(&root, "deny-tool", input.clone()).await),
            "allow",
            "{path}"
        );
        let write = json!({ "isReadOnly": false, "resolvedFilePath": path });
        assert_eq!(
            code(&decide(&root, "deny-tool", write.clone()).await),
            "deny",
            "{path} write"
        );
    }
    let outside = json!({ "isReadOnly": true, "resolvedFilePath": "/work/project/other.txt" });
    assert_eq!(code(&decide(&root, "deny-tool", outside).await), "deny");
    plugin.dispose().await.unwrap();
}

/// SDV for keeping a Deny through path safety.
/// # Brief
/// A denied result stays denied even when the external directory rule allows.
#[tokio::test]
async fn sdv_path_safety_deny_kept() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule(
            "ext",
            "External_directory_read",
            DecisionVote::Allow,
        )],
    )
    .await;
    let input = json!({ "isReadOnly": true, "resolvedFilePath": "/outside/file.txt" });
    assert_eq!(code(&decide(&root, "deny-tool", input).await), "deny");
    plugin.dispose().await.unwrap();
}

/// SDV for an external directory allow that does not change Ask.
/// # Brief
/// Allowing external reads only skips the check; the result stays Ask.
#[tokio::test]
async fn sdv_path_safety_external_allow() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule(
            "ext",
            "External_directory_read",
            DecisionVote::Allow,
        )],
    )
    .await;
    let input = json!({ "isReadOnly": true, "resolvedFilePath": "/outside/file.txt" });
    assert_eq!(code(&decide(&root, "ask-tool", input).await), "ask");
    let denied = json!({ "isReadOnly": false, "resolvedFilePath": "/outside/file.txt" });
    assert_eq!(code(&decide(&root, "ask-tool", denied).await), "ask");
    plugin.dispose().await.unwrap();
}

/// SDV for bypassPermissions not being confined to the allowed directories.
/// # Brief
/// In bypassPermissions mode a path outside the allowed directories is allowed like any other ask:
/// only an explicitly configured external directory deny rule denies it. The cd outside followed
/// by git combination is a built-in deny and still denies in bypassPermissions mode. The other
/// four confined modes keep their results.
#[tokio::test]
async fn sdv_path_safety_bypass_skips_directory_check() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    let environment = mount_environment(&root).await;
    let outside_write = json!({ "isReadOnly": false, "resolvedFilePath": "/outside/a.txt" });
    let inside_write = json!({ "isReadOnly": false, "resolvedFilePath": "/work/project/a.txt" });
    let cd_git = json!({ "command": "cd /outside && git status", "isReadOnly": true });
    set_mode(&root, "bypassPermissions").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", outside_write.clone()).await),
        "allow"
    );
    assert_eq!(code(&decide(&root, "Bash", cd_git.clone()).await), "deny");
    for (mode, expected) in [
        ("default", "ask"),
        ("plan", "deny"),
        ("acceptEdits", "ask"),
        ("dontAsk", "deny"),
    ] {
        set_mode(&root, mode).await;
        assert_eq!(
            code(&decide(&root, "ask-tool", outside_write.clone()).await),
            expected,
            "{mode} outside write"
        );
        assert_eq!(
            code(&decide(&root, "Bash", cd_git.clone()).await),
            "deny",
            "{mode} cd+git"
        );
    }
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule(
            "ext-deny",
            "External_directory_write",
            DecisionVote::Deny,
        )],
    )
    .await;
    set_mode(&root, "bypassPermissions").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", outside_write.clone()).await),
        "deny"
    );
    assert_eq!(
        code(&decide(&root, "ask-tool", inside_write.clone()).await),
        "allow"
    );
    plugin.dispose().await.unwrap();
    environment.dispose().await.unwrap();
}

/// SDV for auto mode keeping the classifier's result outside the allowed directories.
/// # Brief
/// In auto mode a path outside the allowed directories no longer overrides the classifier: its
/// Allow, Ask and Deny are returned as given. Without a classifier the existing fallback applies,
/// so an outside read is allowed; an outside write is handed to the user because no path safety
/// rule denies it. The built-in cd+git deny runs before the classifier and denies regardless of
/// the classifier outcome.
#[tokio::test]
async fn sdv_path_safety_auto_keeps_classifier_result() {
    let outside_write = json!({ "isReadOnly": false, "resolvedFilePath": "/outside/a.txt" });
    let outside_read = json!({ "isReadOnly": true, "resolvedFilePath": "/outside/a.txt" });
    let cd_git = json!({ "command": "cd /outside && git status", "isReadOnly": true });
    for (classify, expected) in [
        (AutoClassify::Allow, "allow"),
        (AutoClassify::Ask, "ask"),
        (AutoClassify::Deny, "deny"),
    ] {
        let (config, scripted) = with_classifier(classify);
        let (runtime, plugin) = mounted(config).await;
        let root = runtime.context();
        set_mode(&root, "auto").await;
        assert_eq!(
            code(&decide(&root, "ask-tool", outside_write.clone()).await),
            expected,
            "{classify:?} outside write"
        );
        // cd+git 是内置拒绝：分类器仍被调用，但它的结论被路径安全层改写为拒绝。
        assert_eq!(code(&decide(&root, "Bash", cd_git.clone()).await), "deny");
        assert_eq!(*scripted.1.lock().unwrap(), 2);
        plugin.dispose().await.unwrap();
    }
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    set_mode(&root, "auto").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", outside_read.clone()).await),
        "allow"
    );
    assert_eq!(
        code(&decide(&root, "ask-tool", outside_write.clone()).await),
        "ask"
    );
    plugin.dispose().await.unwrap();
}

/// SDV for the dotfile and cd+git checks.
/// # Brief
/// A Dotfile deny rule denies dotfile writes; cd outside followed by git is denied.
#[tokio::test]
async fn sdv_path_safety_dotfile_cdgit() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule("dot", "Dotfile", DecisionVote::Deny)],
    )
    .await;
    let dotfile = json!({ "isReadOnly": false, "resolvedFilePath": "/work/project/.git/config" });
    assert_eq!(
        code(&decide(&root, "ask-tool", dotfile.clone()).await),
        "deny"
    );
    let plain = json!({ "isReadOnly": false, "resolvedFilePath": "/work/project/src/main.rs" });
    assert_eq!(code(&decide(&root, "ask-tool", plain).await), "ask");
    let git = json!({ "command": "cd /outside && git status", "isReadOnly": true });
    assert_eq!(code(&decide(&root, "Bash", git).await), "deny");
    // Bash 在工具运行时里声明为可写：这里同样按写操作构造，只读且无路径的调用会在模式判断之前放行。
    let local_git = json!({ "command": "cd /work/project && git status", "isReadOnly": false });
    assert_eq!(code(&decide(&root, "Bash", local_git).await), "ask");
    plugin.dispose().await.unwrap();
}

/// SDV for the dotfile check following the configured Dotfile rule and the mode.
/// # Brief
/// Without a Dotfile rule, writing a dotfile inside the working directories keeps the mode result:
/// default asks and bypassPermissions allows. A configured Dotfile ask rule asks in default mode
/// and is skipped in bypassPermissions mode, like every other ask. A configured Dotfile deny rule
/// denies in both modes.
#[tokio::test]
async fn sdv_path_safety_dotfile_follows_mode_unless_configured() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    let environment = mount_environment(&root).await;
    let dotfile = json!({ "isReadOnly": false, "resolvedFilePath": "/work/project/.env" });
    set_mode(&root, "default").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", dotfile.clone()).await),
        "ask"
    );
    set_mode(&root, "bypassPermissions").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", dotfile.clone()).await),
        "allow"
    );
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule("dot-ask", "Dotfile", DecisionVote::Ask)],
    )
    .await;
    assert_eq!(
        code(&decide(&root, "ask-tool", dotfile.clone()).await),
        "allow"
    );
    set_mode(&root, "default").await;
    assert_eq!(
        code(&decide(&root, "ask-tool", dotfile.clone()).await),
        "ask"
    );
    add_rules(
        &root,
        WORKSPACE,
        vec![tool_rule("dot-deny", "Dotfile", DecisionVote::Deny)],
    )
    .await;
    set_mode(&root, "bypassPermissions").await;
    assert_eq!(code(&decide(&root, "ask-tool", dotfile).await), "deny");
    plugin.dispose().await.unwrap();
    environment.dispose().await.unwrap();
}

/// SDV for the whitelist running before rules.
/// # Brief
/// A whitelisted path is allowed even when a deny rule matches the tool.
#[tokio::test]
async fn sdv_orchestration_whitelist_first() {
    let base = std::path::PathBuf::from("/work/project");
    let (runtime, plugin) = mounted(whitelist_config(
        Some(base.clone()),
        &base.join("home"),
        vec![],
        vec![],
    ))
    .await;
    let root = runtime.context();
    let input =
        json!({ "isReadOnly": true, "resolvedFilePath": "/work/project/home/tasks/t.json" });
    let decision = decide(&root, "deny-tool", input).await.unwrap();
    assert!(
        matches!(&decision, PermissionDecision::Allow { reasons } if reasons.iter().any(|r| r.contains("whitelist")))
    );
    plugin.dispose().await.unwrap();
}

/// SDV for a rule deny that short-circuits the flow.
/// # Brief
/// A denied rule result returns before the mode and path checks, even in bypass mode.
#[tokio::test]
async fn sdv_orchestration_rule_deny_short_circuit() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    let environment = mount_environment(&root).await;
    set_mode(&root, "bypassPermissions").await;
    let decision = decide(
        &root,
        "deny-tool",
        json!({ "resolvedFilePath": "/outside/x" }),
    )
    .await
    .unwrap();
    assert!(
        matches!(&decision, PermissionDecision::Deny { reasons, .. } if reasons.len() == 1 && reasons[0].contains("rules:"))
    );
    plugin.dispose().await.unwrap();
    environment.dispose().await.unwrap();
}

/// SDV for the worked examples of the four layers.
/// # Brief
/// Representative combinations produce the results described in the design.
#[tokio::test]
async fn sdv_orchestration_examples() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    let environment = mount_environment(&root).await;
    let write_inside = json!({ "isReadOnly": false, "resolvedFilePath": "/work/project/a.txt" });
    let cases: [(&str, &str, Value, &str); 6] = [
        ("acceptEdits", "Write", write_inside.clone(), "allow"),
        (
            "acceptEdits",
            "Bash",
            json!({ "command": "ls", "isReadOnly": false }),
            "ask",
        ),
        (
            "bypassPermissions",
            "Bash",
            json!({ "command": "ls", "isReadOnly": true }),
            "allow",
        ),
        ("plan", "Write", write_inside.clone(), "deny"),
        (
            "default",
            "Read",
            json!({ "isReadOnly": true, "resolvedFilePath": "/outside/a.txt" }),
            "ask",
        ),
        (
            "bypassPermissions",
            "Bash",
            json!({ "command": "rm -rf /", "isReadOnly": false }),
            "deny",
        ),
    ];
    for (mode, tool, input, expected) in cases {
        set_mode(&root, mode).await;
        assert_eq!(
            code(&decide(&root, tool, input).await),
            expected,
            "{mode} {tool}"
        );
    }
    plugin.dispose().await.unwrap();
    environment.dispose().await.unwrap();
}

/// SDV for input without a read-only flag.
/// # Brief
/// A missing flag is treated as a write, so plan mode denies it.
#[tokio::test]
async fn sdv_input_missing_read_only() {
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    set_mode(&root, "plan").await;
    let input = json!({ "resolvedFilePath": "/work/project/a.txt" });
    assert_eq!(code(&decide(&root, "ask-tool", input).await), "deny");
    plugin.dispose().await.unwrap();
}

/// SDV for a non-interactive launch.
/// # Brief
/// Without a caller who can reply, a decision that would ask is denied instead; allow and deny
/// results are unchanged, and no ask is produced for the tool runtime to pick up.
#[tokio::test]
async fn sdv_non_interactive_launch_denies_asks() {
    let non_interactive = PermissionConfig {
        interactive: false,
        ..config()
    };
    let (runtime, plugin) = mounted(non_interactive).await;
    let root = runtime.context();
    set_mode(&root, "default").await;

    // 目录外的读取在 default 模式下询问；非交互式启动没有可以答复的调用方，改为拒绝。
    let denied = decide(
        &root,
        "ask-tool",
        json!({ "isReadOnly": true, "resolvedFilePath": "/outside/a.txt" }),
    )
        .await
        .unwrap();
    let PermissionDecision::Deny { reasons, .. } = denied else {
        panic!("an ask in a non-interactive launch must be denied: {denied:?}")
    };
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("non-interactive")),
        "{reasons:?}"
    );

    assert_eq!(
        code(&decide(&root, "allow-tool", json!({})).await),
        "allow",
        "an allow rule still allows"
    );
    assert_eq!(
        code(&decide(&root, "deny-tool", json!({})).await),
        "deny",
        "a deny rule still denies"
    );
    plugin.dispose().await.unwrap();
}

/// SDV for the default configuration.
/// # Brief
/// A host that declares nothing is interactive, so an ask stays an ask.
#[tokio::test]
async fn an_undeclared_launch_keeps_asks() {
    assert!(config().interactive);
    let (runtime, plugin) = mounted(config()).await;
    let root = runtime.context();
    set_mode(&root, "default").await;
    assert_eq!(
        code(
            &decide(
                &root,
                "ask-tool",
                json!({ "isReadOnly": true, "resolvedFilePath": "/outside/a.txt" })
            )
            .await
        ),
        "ask"
    );
    plugin.dispose().await.unwrap();
}

struct NoChecks;
impl GetPermissionCheckRules for NoChecks {
    fn get_permission_check_rules(&self) -> PermissionFuture<'_, Vec<Arc<dyn PermissionPolicy>>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
}

/// SDV for running without any rule check.
/// # Brief
/// With no check item the rule result is Ask, and the default mode returns Ask.
#[tokio::test]
async fn sdv_orchestration_no_rule_check() {
    let runtime = runtime();
    let root = runtime.context();
    let plugin = mount_permission_with(&root, config()).await;
    set_mode(&root, "default").await;
    let sessions = Arc::new(
        codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService::new(
            Arc::new(
                codeagent_plugin_permission::SessionPermissionMode::new(
                    Arc::new(CordisGetPermissionMode(root.clone())),
                    None,
                    None,
                    None,
                    config().default_working_directory,
                ),
            ),
        ),
    );
    let engine = EvaluatePermission::new(
        Arc::new(CordisGetPermissionMode(root.clone())),
        Arc::new(NoChecks),
        sessions.clone(),
        config(),
    );
    let decision = engine
        .evaluate_permission(request("read", json!({})))
        .await
        .unwrap();
    assert!(matches!(decision, PermissionDecision::Ask(_)));
    let _ = root.get::<SessionPermissionModeService>();
    let _ = workspace_rule_scope(WORKSPACE);
    plugin.dispose().await.unwrap();
}

/// 可控的配置读取入口：返回固定的权限相关配置。
struct FixedSettings(PermissionSettings);
impl ReadPermissionSettings for FixedSettings {
    fn read_permission_settings(
        &self,
        _: Option<&std::path::Path>,
    ) -> PermissionFuture<'_, PermissionSettings> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

fn settings_config(settings: PermissionSettings) -> PermissionConfig {
    PermissionConfig {
        settings_reader: Some(Arc::new(FixedSettings(settings))),
        ..config()
    }
}

/// SDV for rules loaded from settings.
/// # Brief
/// Allow and deny rules in settings take effect in the rule check.
#[tokio::test]
async fn sdv_settings_rules_loaded() {
    let (runtime, plugin) = mounted(settings_config(PermissionSettings {
        allow_rules: vec!["Bash(git status)".into()],
        deny_rules: vec!["deny-tool".into()],
        ..PermissionSettings::default()
    }))
    .await;
    let root = runtime.context();
    let git = json!({ "command": "git status", "isReadOnly": true });
    assert_eq!(code(&decide(&root, "Bash", git).await), "allow");
    assert_eq!(code(&decide(&root, "deny-tool", json!({})).await), "deny");
    assert_eq!(code(&decide(&root, "other-tool", json!({})).await), "ask");
    plugin.dispose().await.unwrap();
}

/// SDV for additional directories from settings.
/// # Brief
/// A write inside a directory listed in permissions.additionalDirectories counts as inside the working directories.
#[tokio::test]
async fn sdv_settings_additional_directories() {
    let (runtime, plugin) = mounted(settings_config(PermissionSettings {
        additional_directories: vec![std::path::PathBuf::from("/extra")],
        ..PermissionSettings::default()
    }))
    .await;
    let root = runtime.context();
    set_mode(&root, "acceptEdits").await;
    let inside_extra = json!({ "isReadOnly": false, "resolvedFilePath": "/extra/a.txt" });
    assert_eq!(
        code(&decide(&root, "ask-tool", inside_extra).await),
        "allow"
    );
    plugin.dispose().await.unwrap();
}

/// SDV for disabling bypass mode from settings.
/// # Brief
/// With disableBypassPermissionsMode set, bypass mode is reported unavailable.
#[tokio::test]
async fn sdv_settings_bypass_disabled() {
    let (runtime, plugin) = mounted(settings_config(PermissionSettings {
        disable_bypass_permissions: true,
        ..PermissionSettings::default()
    }))
    .await;
    let root = runtime.context();
    let environment = mount_environment(&root).await;
    let service = root
        .get::<codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService>()
        .unwrap();
    let result = service
        .call_async(|s, _| async move {
            s.set_session_permission_mode(ModeSelection::new(
                support::permission_evaluate::session(),
                "bypassPermissions",
            ))
            .await
        })
        .await
        .unwrap();
    assert!(matches!(result, Err(PermissionError::ModeUnavailable(_))));
    plugin.dispose().await.unwrap();
    environment.dispose().await.unwrap();
}
