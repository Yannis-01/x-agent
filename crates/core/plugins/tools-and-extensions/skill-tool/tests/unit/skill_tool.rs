//! Pure behaviour of the `Skill` tool over real catalogues.

use super::*;
use codeagent_plugin_command_management::CommandCatalog;
use codeagent_plugin_skill_management::{FileSystemSkillProvider, SkillCatalog};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;
use tool_execution_contracts::ToolRuntimeError;

/// 技能使用记录写进用户主目录下的全局状态文件。测试把主目录指向一个临时
/// 目录，不改动真实的文件。
fn isolate_usage_dir() {
    static DIRECTORY: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let directory = DIRECTORY.get_or_init(|| tempfile::tempdir().unwrap());
    // SAFETY: these tests all set the same value.
    unsafe {
        std::env::set_var("USERPROFILE", directory.path());
        std::env::set_var("HOME", directory.path());
    }
}

fn write_skill(root: &Path, name: &str, body: &str, description: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n"),
    )
    .unwrap();
}

fn write_command(root: &Path, relative: &str, body: &str, description: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        format!("---\ndescription: {description}\n---\n{body}\n"),
    )
    .unwrap();
}

struct Fix {
    _dir: TempDir,
    sources: Sources,
    /// RAII handles: dropping them unregisters the providers, so they must
    /// outlive every assertion that reads the catalogues.
    _handles: (
        skill_command_contracts::SkillProviderRegistration,
        skill_command_contracts::CommandProviderRegistration,
    ),
}

fn fix(skills: &[(&str, &str, &str)], commands: &[(&str, &str, &str)]) -> Fix {
    let dir = TempDir::new().unwrap();
    let skills_dir = dir.path().join("skills");
    let commands_dir = dir.path().join("commands");
    fs::create_dir_all(&skills_dir).unwrap();
    fs::create_dir_all(&commands_dir).unwrap();
    for (n, d, b) in skills {
        write_skill(&skills_dir, n, b, d);
    }
    for (r, d, b) in commands {
        write_command(&commands_dir, r, b, d);
    }
    let skill_catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let skill_handle =
        skill_catalog.register_provider(Arc::new(FileSystemSkillProvider::user(&skills_dir)));
    let command_catalog = CommandCatalogService::new(CommandCatalog::new());
    let command_handle = command_catalog.register_provider(Arc::new(
        codeagent_plugin_command_management::FileSystemCommandProvider::user(&commands_dir),
    ));
    Fix {
        _dir: dir,
        sources: Sources {
            skills: Some(skill_catalog),
            commands: Some(command_catalog),
            // No registry: the tool falls back to its own "command wins" rule.
            registry: None,
        },
        _handles: (skill_handle, command_handle),
    }
}

fn call(tool: &SkillTool, name: &str) -> Result<String, ToolRuntimeError> {
    tool.execute(&serde_json::json!({ "name": name }), None)
}

fn text(body: &str) -> &str {
    body
}

#[test]
fn description_is_a_fixed_instruction_and_names_no_asset() {
    isolate_usage_dir();
    // The description is built once at registration, while a call resolves
    // the name against the catalogues as they are at call time. So it must
    // not carry a listing: after a same-named asset is replaced, a stale
    // listing would lead the model to expect one body and receive another.
    // The listing is provided per request by the context injection instead.
    let f = fix(
        &[
            ("code-review", "Review a change", "x"),
            ("safe-edit", "Edit safely", "y"),
        ],
        &[("team/fix.md", "Fix an issue", "z")],
    );
    let tool = SkillTool::new(f.sources.clone());
    let (name, description, _) = tool.schema();
    assert_eq!(name, SKILL_TOOL_NAME);
    assert!(description.contains("Load a skill or prompt command by name"));
    for asset in [
        "code-review",
        "safe-edit",
        "team:fix",
        "Review a change",
        "Fix an issue",
    ] {
        assert!(
            !description.contains(asset),
            "the description must not name an asset, found {asset:?} in: {description}"
        );
    }
}

#[test]
fn description_is_the_same_whatever_sources_the_tool_has() {
    isolate_usage_dir();
    // With catalogues, without them, and with empty ones: one description.
    let with = fix(&[("a", "A", "a")], &[("b.md", "B", "b")]);
    let bare = SkillTool::new(Sources::default());
    assert_eq!(
        SkillTool::new(with.sources.clone()).schema().1,
        bare.schema().1
    );
    assert_eq!(describe(), bare.schema().1);
}

#[test]
fn loads_a_skill_body_and_a_command_body() {
    isolate_usage_dir();
    let f = fix(
        &[("review", "d", "SKILL BODY")],
        &[("deploy.md", "d", "COMMAND BODY")],
    );
    let tool = SkillTool::new(f.sources.clone());
    assert_eq!(text(&call(&tool, "review").unwrap()), "SKILL BODY");
    assert_eq!(text(&call(&tool, "deploy").unwrap()), "COMMAND BODY");
    // Namespace form resolves to the nested file.
    let f2 = fix(&[], &[("team/fix.md", "d", "NESTED")]);
    let tool2 = SkillTool::new(f2.sources.clone());
    assert_eq!(text(&call(&tool2, "team:fix").unwrap()), "NESTED");
}

#[test]
fn command_wins_over_a_skill_with_the_same_name() {
    isolate_usage_dir();
    // Without a slash registry the tool keeps its own rule: a command wins.
    let f = fix(
        &[("shared", "d", "from skill")],
        &[("shared.md", "d", "from command")],
    );
    let tool = SkillTool::new(f.sources.clone());
    assert_eq!(text(&call(&tool, "shared").unwrap()), "from command");
}

#[test]
fn with_a_registry_a_shared_name_loads_the_side_the_listing_shows() {
    isolate_usage_dir();
    // The context listing is built from the slash registry, which keeps the
    // handler registered first. The tool must load that same side, or the
    // model would read one asset's description and receive another's body.
    let f = fix(
        &[("shared", "the skill", "from skill")],
        &[("shared.md", "the command", "from command")],
    );
    let registry = skill_command_contracts::SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    );

    // 1. The skill registered first (the skill catalogue mounts first in
    //    bootstrap): the listing describes the skill, so the tool loads it.
    //    Each synchroniser files its registration with its origin, so the
    //    registry records which side holds the name.
    let mut first = registry
        .register_as(
            "shared",
            "the skill",
            &[],
            skill_command_contracts::SlashCommandOrigin::Skill,
            Arc::new(Noop),
        )
        .unwrap();
    let tool = SkillTool::new(Sources {
        registry: Some(registry.clone()),
        ..f.sources.clone()
    });
    assert_eq!(text(&call(&tool, "shared").unwrap()), "from skill");

    // The decision comes from the recorded origin, not from the description
    // text: even when the registered description is identical to the
    // command's, the name is still the skill's.
    first.update_description("the command");
    assert_eq!(text(&call(&tool, "shared").unwrap()), "from skill");

    // 2. The command registered first instead: now the command is what the
    //    listing shows and what the tool loads.
    drop(first);
    let _command_first = registry
        .register_as(
            "shared",
            "the command",
            &[],
            skill_command_contracts::SlashCommandOrigin::Command,
            Arc::new(Noop),
        )
        .unwrap();
    assert_eq!(text(&call(&tool, "shared").unwrap()), "from command");

    // 3. The name is not registered at all: the catalogues decide, and a
    //    command still wins over a same-named skill.
    drop(_command_first);
    assert_eq!(text(&call(&tool, "shared").unwrap()), "from command");

    // 4. A command from another plugin holds the name: its origin is `Other`,
    //    which the tool does not treat as a skill, so the catalogues decide.
    let _other = registry
        .register("shared", "from a plugin", &[], Arc::new(Noop))
        .unwrap();
    assert_eq!(text(&call(&tool, "shared").unwrap()), "from command");
}

/// Only registered so the registry has a handler; never executed here.
struct Noop;

impl skill_command_contracts::SlashCommandHandler for Noop {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a skill_command_contracts::SlashCommandContext<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        skill_command_contracts::SlashCommandResult,
                        skill_command_contracts::SlashCommandError,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            Ok(skill_command_contracts::SlashCommandResult::Text(
                String::new(),
            ))
        })
    }
}

#[test]
fn works_with_only_one_catalogue_mounted() {
    isolate_usage_dir();
    let both = fix(&[("s", "d", "SKILL")], &[("c.md", "d", "CMD")]);
    let only_skills = SkillTool::new(Sources {
        skills: both.sources.skills.clone(),
        commands: None,
        registry: None,
    });
    assert_eq!(text(&call(&only_skills, "s").unwrap()), "SKILL");
    let err = call(&only_skills, "c").unwrap_err();
    assert!(
        matches!(err, ToolRuntimeError::InvalidInput { ref detail, .. } if detail.contains("c is not an available"))
    );

    let only_commands = SkillTool::new(Sources {
        skills: None,
        commands: both.sources.commands.clone(),
        registry: None,
    });
    assert_eq!(text(&call(&only_commands, "c").unwrap()), "CMD");
}

#[test]
fn disabled_skills_are_not_loadable() {
    isolate_usage_dir();
    // A disabled skill is refused at load time. Which assets are advertised
    // is the context injection's concern, not the tool description's.
    let f = fix(&[("off", "d", "body"), ("on", "d", "body")], &[]);
    f.sources
        .skills
        .as_ref()
        .unwrap()
        .set_enabled("off", false)
        .unwrap();
    let tool = SkillTool::new(f.sources.clone());
    let err = call(&tool, "off").unwrap_err();
    assert!(
        matches!(err, ToolRuntimeError::Execution { ref detail } if detail.contains("off is disabled"))
    );
    // The enabled sibling still loads through the same tool.
    assert_eq!(text(&call(&tool, "on").unwrap()), "body");
}

#[test]
fn unknown_name_is_an_invalid_input_not_an_execution_failure() {
    isolate_usage_dir();
    let f = fix(&[("known", "d", "x")], &[]);
    let tool = SkillTool::new(f.sources.clone());
    let err = call(&tool, "nope").unwrap_err();
    assert!(
        matches!(err, ToolRuntimeError::InvalidInput { name, ref detail }
        if name.as_str() == SKILL_TOOL_NAME && detail.contains("nope"))
    );
}

#[test]
fn missing_or_blank_name_argument_is_rejected() {
    isolate_usage_dir();
    let f = fix(&[], &[]);
    let tool = SkillTool::new(f.sources.clone());
    for args in [
        serde_json::json!({}),
        serde_json::json!({ "name": "" }),
        serde_json::json!({ "name": "  " }),
        serde_json::json!({ "name": 42_i32 }),
    ] {
        let err = tool.execute(&args, None).unwrap_err();
        assert!(
            matches!(err, ToolRuntimeError::InvalidInput { ref detail, .. } if detail.contains("`name`")),
            "{args}"
        );
    }
}

#[test]
fn the_listing_follows_file_changes_without_reregistering() {
    isolate_usage_dir();
    // A skill added after the tool was registered is loadable without any
    // re-registration: the call resolves against the current catalogues.
    let f = fix(&[], &[]);
    let tool = SkillTool::new(f.sources.clone());
    let _ = tool;
    // The fixture dirs are gone from scope, so build a fresh one on disk.
    let dir = TempDir::new().unwrap();
    let skills_dir = dir.path().join("skills");
    fs::create_dir_all(&skills_dir).unwrap();
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let _handle = catalog.register_provider(Arc::new(FileSystemSkillProvider::user(&skills_dir)));
    let tool = SkillTool::new(Sources {
        skills: Some(catalog),
        commands: None,
        registry: None,
    });
    assert!(call(&tool, "late").is_err(), "not there yet");
    write_skill(&skills_dir, "late", "LATE", "added later");
    let (name, _, schema) = tool.schema();
    assert_eq!(name, SKILL_TOOL_NAME);
    assert_eq!(schema["required"], serde_json::json!(["name"]));
    assert_eq!(text(&call(&tool, "late").unwrap()), "LATE");
}

#[test]
fn loading_is_parallel_and_has_no_side_effects() {
    isolate_usage_dir();
    let tool = SkillTool::new(Sources::default());
    assert_eq!(
        tool.execution_mode(&serde_json::json!({})),
        ToolExecutionMode::Parallel
    );
}

/// 对指定名称始终返回 `Locked` 的命令 Provider，用来模拟被锁定的命令。
struct Locking {
    name: &'static str,
}

impl skill_command_contracts::CommandProvider for Locking {
    fn list(&self) -> Result<Vec<skill_command_contracts::CommandSummary>, ExtensionError> {
        Ok(Vec::new())
    }
    fn get(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::CommandDefinition, ExtensionError> {
        if name == self.name {
            return Err(ExtensionError::Locked(name.to_owned()));
        }
        Err(ExtensionError::NotFound(name.to_owned()))
    }
}

#[test]
fn a_command_that_fails_to_load_is_never_replaced_by_a_same_named_skill() {
    isolate_usage_dir();
    // Only `NotFound` may fall through to the skill catalogue. A command that
    // is locked, or a catalogue that is unavailable, must surface its own
    // error: silently loading the same-named skill would hand the model a
    // different instruction than the one the tool description advertised.
    let dir = TempDir::new().unwrap();
    let skills_dir = dir.path().join("skills");
    fs::create_dir_all(&skills_dir).unwrap();
    write_skill(&skills_dir, "deploy", "THE SKILL BODY", "a skill");
    let skill_catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let _skill_handle =
        skill_catalog.register_provider(Arc::new(FileSystemSkillProvider::user(&skills_dir)));
    let command_catalog = CommandCatalogService::new(CommandCatalog::new());
    let _command_handle = command_catalog.register_provider(Arc::new(Locking { name: "deploy" }));
    let tool = SkillTool::new(Sources {
        skills: Some(skill_catalog),
        commands: Some(command_catalog),
        registry: None,
    });

    // A locked command reports the lock; the skill body never leaks out.
    let error = call(&tool, "deploy").unwrap_err();
    assert!(
        matches!(error, ToolRuntimeError::Execution { ref detail } if detail.contains("locked")),
        "{error:?}"
    );
    // A name the command catalogue does not have still falls back to a skill.
    write_skill(&skills_dir, "plain", "PLAIN", "another skill");
    assert_eq!(text(&call(&tool, "plain").unwrap()), "PLAIN");
}

/// Writes a skill whose frontmatter carries the given extra fields.
fn write_skill_with(root: &Path, name: &str, fields: &str, body: &str, description: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n{fields}---\n{body}\n"),
    )
    .unwrap();
}

#[test]
fn the_two_model_switches_hide_and_stop_independently() {
    isolate_usage_dir();
    // `disable-model-execution` (A) stops the model from calling a skill;
    // `disable-model-invocation` (B) keeps it out of the context listing.
    let dir = TempDir::new().unwrap();
    let skills_dir = dir.path().join("skills");
    fs::create_dir_all(&skills_dir).unwrap();
    write_skill_with(
        &skills_dir,
        "locked",
        "disable-model-execution: true\n",
        "Locked body.",
        "d",
    );
    write_skill_with(
        &skills_dir,
        "hidden",
        "disable-model-invocation: true\n",
        "Hidden body.",
        "d",
    );
    write_skill_with(&skills_dir, "plain", "", "Plain body.", "d");
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let _handle = catalog.register_provider(Arc::new(FileSystemSkillProvider::user(&skills_dir)));
    let sources = Sources {
        skills: Some(catalog.clone()),
        commands: None,
        registry: None,
    };
    let summary = |name: &str| {
        catalog
            .list()
            .unwrap()
            .into_iter()
            .find(|skill| skill.name == name)
            .unwrap()
    };

    // A skill that is often used stays in the context; one that is not has
    // B set for it by the system, and a `user-only` skill has both set.
    assert!(summary("plain").listed_for_model());
    assert!(summary("plain").invocable_by_model());
    // A on, B off: listed, but the model cannot load it.
    assert!(summary("locked").listed_for_model());
    assert!(!summary("locked").invocable_by_model());
    // A off, B on: not listed, but the model can load it once it knows the name.
    assert!(!summary("hidden").listed_for_model());
    assert!(summary("hidden").invocable_by_model());

    let tool = SkillTool::new(sources.clone());
    let err = call(&tool, "locked").unwrap_err();
    assert!(
        matches!(err, ToolRuntimeError::Execution { ref detail } if detail.contains("locked is not available to the model")),
        "{err:?}"
    );
    assert_eq!(text(&call(&tool, "hidden").unwrap()), "Hidden body.");
    assert_eq!(text(&call(&tool, "plain").unwrap()), "Plain body.");

    // A `user-only` skill has both switches on.
    catalog
        .set_state("plain", skill_command_contracts::SkillState::UserOnly)
        .unwrap();
    assert!(!summary("plain").listed_for_model());
    assert!(!summary("plain").invocable_by_model());
    assert!(call(&tool, "plain").is_err());
    // The user may still call it.
    assert!(summary("plain").invocable_by_user());

    // Search covers what the model may call, listed or not.
    let search = SkillSearchTool::new(sources);
    let hidden = search
        .execute(&serde_json::json!({ "query": "select:hidden" }))
        .unwrap();
    assert!(hidden.contains("- hidden: d"), "{hidden}");
    let locked = search
        .execute(&serde_json::json!({ "query": "select:locked" }))
        .unwrap();
    assert_eq!(locked, "No matching skills found.");
}
