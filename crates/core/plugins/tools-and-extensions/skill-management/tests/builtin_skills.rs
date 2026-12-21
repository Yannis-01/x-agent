//! 内置技能：按设计登记、条件、别名、必需的 MCP 服务器、可见性回调，以及参考文件的
//! 提取。
//!
//! 测试通过 [`Probes`] 给出固定的环境答案。

use codeagent_plugin_skill_management::{
    BUNDLED_SKILL_NAMES, BuiltinField, BuiltinRegistry, BuiltinSkill, BuiltinSkillProvider,
    BuiltinSkills, ExtractError, Probes, ReferenceFile, SkillCatalog, SkillSlashSync, register_all,
};
use core_contracts::CancellationToken;
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillProvider, SkillState, SlashCommandRegistryService,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

/// 一个测试用的内置技能：没有条件，名称是 `sample`。
static SAMPLE: BuiltinSkill = BuiltinSkill {
    name: "sample",
    description: "A sample built-in skill for the tests.",
    body: "Sample instructions.\n",
    when_to_use: None,
    argument_hint: None,
    allowed_tools: &[],
    user_invocable: true,
    fields: BuiltinField {
        aliases: &["example"],
        required_mcp: &[],
        explicit_invocation_only: false,
        visible: None,
        reference_files: &[],
    },
};

/// 一个要求 MCP 服务器 `docs` 已连接的内置技能。
static NEEDS_DOCS: BuiltinSkill = BuiltinSkill {
    name: "needs-docs",
    description: "A built-in skill that needs the docs server.",
    body: "Use the docs.\n",
    when_to_use: None,
    argument_hint: None,
    allowed_tools: &[],
    user_invocable: true,
    fields: BuiltinField {
        aliases: &[],
        required_mcp: &["docs"],
        explicit_invocation_only: false,
        visible: None,
        reference_files: &[],
    },
};

static VISIBLE: AtomicBool = AtomicBool::new(true);

/// 可见性回调：读取测试设置的开关。
fn is_visible() -> bool {
    VISIBLE.load(Ordering::SeqCst)
}

/// 一个带可见性回调的内置技能。
static TOGGLED: BuiltinSkill = BuiltinSkill {
    name: "toggled",
    description: "A built-in skill that is visible only while a switch is on.",
    body: "Sometimes visible.\n",
    when_to_use: None,
    argument_hint: None,
    allowed_tools: &[],
    user_invocable: true,
    fields: BuiltinField {
        aliases: &[],
        required_mcp: &[],
        explicit_invocation_only: false,
        visible: Some(is_visible),
        reference_files: &[],
    },
};

/// 一个带有参考文件的内置技能。
static WITH_FILES: BuiltinSkill = BuiltinSkill {
    name: "with-files",
    description: "A built-in skill that ships reference files.",
    body: "Read the reference files when you need them.\n",
    when_to_use: None,
    argument_hint: None,
    allowed_tools: &[],
    user_invocable: true,
    fields: BuiltinField {
        aliases: &[],
        required_mcp: &[],
        explicit_invocation_only: false,
        visible: None,
        reference_files: &[
            ReferenceFile {
                path: "notes/basics.md",
                content: "# Basics\n",
            },
            ReferenceFile {
                path: "cheatsheet.txt",
                content: "sample\n",
            },
        ],
    },
};

fn names(builtin: &dyn BuiltinSkills) -> Vec<&'static str> {
    builtin
        .list_builtins()
        .into_iter()
        .map(|skill| skill.name)
        .collect()
}

fn probes(
    policy: fn(&str) -> bool,
    cron_disabled: bool,
    connected_mcp: Vec<&'static str>,
) -> Probes {
    Probes {
        policy: Arc::new(policy),
        cron_disabled: Arc::new(move || cron_disabled),
        connected_mcp: Arc::new(move || {
            connected_mcp
                .iter()
                .map(|name| (*name).to_owned())
                .collect()
        }),
    }
}

#[test]
fn the_design_registers_seven_skills_at_startup_and_two_on_condition() {
    let registry = BuiltinRegistry::default();
    register_all(&registry);
    // 两个条件默认都成立：定时运行没有被关闭，策略没有限制。
    let mut listed = names(&registry);
    listed.sort_unstable();
    let mut expected = BUNDLED_SKILL_NAMES;
    expected.sort_unstable();
    assert_eq!(listed, expected);
}

#[test]
fn a_conditional_skill_stays_out_until_its_condition_holds() {
    let denied = BuiltinRegistry::new(probes(|_| false, false, Vec::new()));
    register_all(&denied);
    let listed = names(&denied);
    assert!(!listed.contains(&"schedule"), "{listed:?}");
    assert!(listed.contains(&"loop"), "{listed:?}");

    let no_cron = BuiltinRegistry::new(probes(|_| true, true, Vec::new()));
    register_all(&no_cron);
    let listed = names(&no_cron);
    assert!(!listed.contains(&"loop"), "{listed:?}");
    assert!(listed.contains(&"schedule"), "{listed:?}");
    assert!(
        no_cron.get_builtin_skill("loop").is_none(),
        "a skill whose condition does not hold cannot be fetched"
    );

    let both = BuiltinRegistry::new(probes(|_| false, true, Vec::new()));
    register_all(&both);
    assert_eq!(names(&both).len(), BUNDLED_SKILL_NAMES.len() - 2);
}

#[test]
fn only_the_remote_sessions_policy_decides_the_schedule_skill() {
    fn allow_only(policy: &str) -> bool {
        policy == "allow_remote_sessions"
    }
    let registry = BuiltinRegistry::new(probes(allow_only, false, Vec::new()));
    register_all(&registry);
    assert!(names(&registry).contains(&"schedule"));
}

#[test]
fn an_alias_names_the_skill_and_a_skill_is_registered_once() {
    let registry = BuiltinRegistry::default();
    registry.register_startup(&SAMPLE);
    registry.register_startup(&SAMPLE);
    assert_eq!(names(&registry), ["sample"]);
    assert_eq!(
        registry
            .get_builtin_skill("example")
            .map(|skill| skill.name),
        Some("sample")
    );
    assert_eq!(
        registry.get_builtin_skill("sample").map(|skill| skill.name),
        Some("sample")
    );
    assert!(registry.get_builtin_skill("nope").is_none());
}

#[test]
fn a_skill_that_needs_an_mcp_server_is_available_once_it_is_connected() {
    let disconnected = BuiltinRegistry::new(probes(|_| true, false, Vec::new()));
    disconnected.register_startup(&NEEDS_DOCS);
    assert!(names(&disconnected).is_empty());

    let connected = BuiltinRegistry::new(probes(|_| true, false, vec!["Docs"]));
    connected.register_startup(&NEEDS_DOCS);
    assert_eq!(names(&connected), ["needs-docs"]);
}

#[test]
fn the_visibility_callback_is_asked_on_every_query() {
    let registry = BuiltinRegistry::default();
    registry.register_startup(&TOGGLED);
    assert_eq!(names(&registry), ["toggled"]);
    VISIBLE.store(false, Ordering::SeqCst);
    assert!(
        names(&registry).is_empty() && registry.get_builtin_skill("toggled").is_none(),
        "the skill is neither listed nor fetched while it is not visible"
    );
    VISIBLE.store(true, Ordering::SeqCst);
    assert_eq!(names(&registry), ["toggled"]);
}

#[test]
fn the_catalogue_source_follows_the_registry() {
    let registry = Arc::new(BuiltinRegistry::default());
    register_all(registry.as_ref());
    let provider = BuiltinSkillProvider::new(registry.clone());
    let listed = provider.list().expect("listed");
    assert_eq!(listed.len(), BUNDLED_SKILL_NAMES.len());
    for skill in &listed {
        assert_eq!(skill.scope, ExtensionScope::Builtin);
        assert_eq!(skill.state, SkillState::On);
        assert_eq!(skill.path, "", "a built-in skill has no location on disk");
        assert_eq!(
            skill.invocable_by_user(),
            skill.name != "keybindings-help",
            "{}",
            skill.name
        );
        // `loop` and `schedule` follow the pre-refactor code: the model may invoke
        // them on its own, so they are listed for it.
        let expected_hidden = matches!(skill.name.as_str(), "batch" | "debug" | "skillify");
        assert_eq!(skill.listed_for_model(), !expected_hidden, "{}", skill.name);
    }
    for name in BUNDLED_SKILL_NAMES {
        let definition = provider.get(name).expect("loaded");
        assert_eq!(definition.summary.name, name);
        assert!(
            definition.content.trim().len() > 100,
            "`{name}` has no instructions"
        );
    }
    assert!(
        matches!(
            provider.get("no-such-skill"),
            Err(ExtensionError::NotFound(_))
        ),
        "an unknown name is not found"
    );
}

#[test]
fn reference_files_are_extracted_once_and_never_overwritten() {
    let directory = TempDir::new().unwrap();
    let registry = BuiltinRegistry::default();
    registry.register_startup(&WITH_FILES);
    let root = directory.path().join("with-files");
    let written = registry
        .extract_reference_files("with-files", &root)
        .expect("extracted");
    let basics = root.join("notes").join("basics.md");
    let cheatsheet = root.join("cheatsheet.txt");
    assert_eq!(written, vec![basics.clone(), cheatsheet.clone()]);
    assert_eq!(std::fs::read_to_string(&basics).unwrap(), "# Basics\n");
    assert_eq!(std::fs::read_to_string(&cheatsheet).unwrap(), "sample\n");

    // 用户改过的文件保持原样。
    std::fs::write(&cheatsheet, "changed by the user\n").unwrap();
    let again = registry
        .extract_reference_files("with-files", &root)
        .expect("extracted");
    assert_eq!(again, written);
    assert_eq!(
        std::fs::read_to_string(&cheatsheet).unwrap(),
        "changed by the user\n"
    );
}

#[test]
fn reference_files_stay_inside_the_extraction_directory() {
    static ESCAPING: BuiltinSkill = BuiltinSkill {
        name: "escaping",
        description: "A built-in skill with an unsafe reference file.",
        body: "No instructions.\n",
        when_to_use: None,
        argument_hint: None,
        allowed_tools: &[],
        user_invocable: true,
        fields: BuiltinField {
            aliases: &[],
            required_mcp: &[],
            explicit_invocation_only: false,
            visible: None,
            reference_files: &[ReferenceFile {
                path: "../outside.txt",
                content: "escapes\n",
            }],
        },
    };
    let directory = TempDir::new().unwrap();
    let registry = BuiltinRegistry::default();
    registry.register_startup(&ESCAPING);
    let root = directory.path().join("escaping");
    assert!(matches!(
        registry.extract_reference_files("escaping", &root),
        Err(ExtractError::UnsafePath(path)) if path == "../outside.txt"
    ));
    assert!(!directory.path().join("outside.txt").exists());
}

#[test]
fn reference_files_do_not_pass_through_a_file_that_is_not_a_directory() {
    let directory = TempDir::new().unwrap();
    let root = directory.path().join("with-files");
    // `notes` 本该是目录，这里事先放一个普通文件。
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes"), "a file\n").unwrap();
    let registry = BuiltinRegistry::default();
    registry.register_startup(&WITH_FILES);
    assert!(matches!(
        registry.extract_reference_files("with-files", &root),
        Err(ExtractError::NotDirectory(_))
    ));
}

#[test]
fn reference_files_need_an_available_skill() {
    let directory = TempDir::new().unwrap();
    let registry = BuiltinRegistry::default();
    assert!(matches!(
        registry.extract_reference_files("with-files", directory.path()),
        Err(ExtractError::NotFound(name)) if name == "with-files"
    ));
}

#[tokio::test]
async fn a_built_in_skill_is_a_slash_command_under_its_name_and_its_aliases() {
    let registry = Arc::new(BuiltinRegistry::default());
    registry.register_startup(&SAMPLE);
    let catalogue = SkillCatalog::new(None);
    let provider = Arc::new(BuiltinSkillProvider::new(registry.clone()));
    catalogue.register_provider(provider.clone());
    let catalog = Arc::new(skill_command_contracts::SkillCatalogService::new(catalogue));
    let commands = SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    );
    // 同步器被释放时会注销它登记的命令，所以要一直保留到调用结束。
    let sync = SkillSlashSync::new().with_builtin(registry.clone());
    sync.sync(&commands, &catalog, provider.list().expect("listed"));

    let context = skill_command_contracts::SlashCommandContext {
        directory: None,
        session_id: None,
        cancellation: CancellationToken::default(),
    };
    for name in ["/sample", "/example"] {
        assert_eq!(
            commands.dispatch_line(name, &context).await.unwrap(),
            skill_command_contracts::SlashCommandResult::Submit("Sample instructions.".to_owned()),
            "{name}"
        );
    }
}
