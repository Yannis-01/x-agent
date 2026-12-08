//! 命令的策略字段、按工作目录扫描、逐级向上的项目目录和来源的作用域。

use codeagent_plugin_command_management::{
    CommandCatalog, CommandConfig, FileSystemCommandProvider,
};
use skill_command_contracts::{
    Caller, CommandCatalogBackend, CommandCatalogService, CommandProvider, ExtensionError,
    ExtensionScope, RunContext,
};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;

fn write_command(root: &Path, relative: &str, frontmatter: &str, body: &str) {
    let file = root.join(relative);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, format!("---\n{frontmatter}---\n{body}\n")).unwrap();
}

fn names(catalogue: &CommandCatalog, directory: Option<&Path>) -> Vec<String> {
    catalogue
        .list_at(directory)
        .unwrap()
        .into_iter()
        .map(|command| command.name)
        .collect()
}

#[test]
fn the_policy_fields_of_a_command_are_parsed_and_hints_are_derived() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(
        user.path(),
        "review.md",
        "description: Review a change\nname: Code review\nargument-hint: \"[branch]\"\n\
         arguments: branch severity\nmodel: default\neffort: high\ncontext: fork\n\
         agent: reviewer\nallowed-tools: [Read, Grep]\nversion: \"1.2.0\"\n",
        "Review $branch.",
    );
    write_command(
        user.path(),
        "fix.md",
        "description: Fix an issue\n",
        "Fix $1 then $ARGUMENTS, again $0 and $2.",
    );
    let catalogue = CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap();

    let review = catalogue.get("review").unwrap().summary;
    assert_eq!(review.fields.display_name.as_deref(), Some("Code review"));
    assert_eq!(review.fields.version.as_deref(), Some("1.2.0"));
    assert_eq!(review.fields.hints, ["[branch]"]);
    let policy = &review.fields.policy;
    assert_eq!(policy.arguments, ["branch", "severity"]);
    assert_eq!(policy.model.as_deref(), Some("default"));
    assert_eq!(policy.context, RunContext::Fork);
    assert_eq!(policy.agent.as_deref(), Some("reviewer"));
    assert_eq!(policy.allowed_tools, ["Read", "Grep"]);

    let fix = catalogue.get("fix").unwrap().summary;
    assert_eq!(
        fix.fields.hints,
        ["$1", "$ARGUMENTS", "$0", "$2"],
        "placeholders are listed in the order of their first appearance"
    );
}

#[test]
fn the_calling_switches_of_a_command_are_honoured() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(
        user.path(),
        "hidden.md",
        "user-invocable: false\n",
        "For the model.",
    );
    write_command(
        user.path(),
        "tool-only.md",
        "hide-from-slash-command-tool: true\n",
        "Hidden.",
    );
    write_command(user.path(), "open.md", "description: Open\n", "Open.");
    let catalogue = CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap(),
    );

    let hidden = catalogue.get("hidden").unwrap().summary;
    assert!(!hidden.invocable_by_user());
    assert!(hidden.listed_for_model());
    assert!(matches!(
        catalogue.load_for("hidden", Caller::User, None),
        Err(ExtensionError::NotInvocable(_, _))
    ));
    assert!(catalogue.load_for("hidden", Caller::Model, None).is_ok());

    let tool_only = catalogue.get("tool-only").unwrap().summary;
    assert!(!tool_only.invocable_by_user());
    assert!(!tool_only.listed_for_model());
    assert!(catalogue.load_for("open", Caller::User, None).is_ok());
}

#[test]
fn commands_follow_the_directory_of_the_request_and_walk_up_to_the_repository_root() {
    let user = TempDir::new().unwrap();
    let repository = TempDir::new().unwrap();
    fs::create_dir_all(repository.path().join(".git")).unwrap();
    let nested = repository.path().join("packages").join("one");
    // Repository root, an intermediate directory and the working directory each
    // carry commands; the working directory also has a local one.
    write_command(
        &repository.path().join(".cac").join("commands"),
        "root.md",
        "",
        "Root.",
    );
    write_command(
        &repository.path().join(".cac").join("commands"),
        "shared.md",
        "",
        "Root shared.",
    );
    write_command(
        &repository
            .path()
            .join("packages")
            .join(".cac")
            .join("commands"),
        "middle.md",
        "",
        "Middle.",
    );
    write_command(
        &nested.join(".cac").join("commands"),
        "shared.md",
        "",
        "Nearest shared.",
    );
    write_command(
        &nested.join(".cac").join("commands"),
        "near.md",
        "",
        "Near.",
    );
    write_command(
        &nested.join(".cac").join("local").join("commands"),
        "mine.md",
        "",
        "Local to me.",
    );
    write_command(user.path(), "personal.md", "", "Personal.");
    // The default project root is an empty directory.
    let project = TempDir::new().unwrap();
    let catalogue = CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap();

    let listed = catalogue.list_at(Some(&nested)).unwrap();
    let by = |name: &str| {
        listed
            .iter()
            .find(|command| command.name == name)
            .unwrap_or_else(|| panic!("{name} is listed: {listed:?}"))
    };
    assert_eq!(
        names(&catalogue, Some(&nested)),
        ["middle", "mine", "near", "personal", "root", "shared"]
    );
    // The nearest directory wins for a name that exists on several levels.
    assert_eq!(
        by("shared").path,
        nested
            .join(".cac")
            .join("commands")
            .join("shared.md")
            .to_string_lossy()
            .replace('\\', "/")
    );
    assert_eq!(by("middle").scope, ExtensionScope::Project);
    assert_eq!(by("root").scope, ExtensionScope::Project);
    assert_eq!(by("mine").scope, ExtensionScope::Local);
    assert_eq!(by("personal").scope, ExtensionScope::User);
    assert_eq!(
        catalogue.get_at("shared", Some(&nested)).unwrap().content,
        "Nearest shared."
    );
    // Without a directory only the user's commands and the configured project
    // root are read.
    assert_eq!(names(&catalogue, None), ["personal"]);
}

#[test]
fn the_upward_walk_stops_before_the_home_directory() {
    let user = TempDir::new().unwrap();
    // The temporary directory lies below the user's home directory, which also
    // holds `.cac/commands`. Walking up must not reach it: those are the user's
    // own commands, not project commands.
    let working = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "personal.md", "", "Personal.");
    let catalogue = CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap();
    let listed = catalogue.list_at(Some(working.path())).unwrap();
    let personal: Vec<_> = listed
        .iter()
        .filter(|command| command.name == "personal")
        .collect();
    assert_eq!(personal.len(), 1, "{listed:?}");
    assert_eq!(personal[0].scope, ExtensionScope::User);
}

#[test]
fn removal_addresses_the_copy_in_the_requested_scope_and_directory() {
    let user = TempDir::new().unwrap();
    let working = TempDir::new().unwrap();
    write_command(user.path(), "shared.md", "", "User.");
    write_command(
        &working.path().join(".cac").join("commands"),
        "shared.md",
        "",
        "Project.",
    );
    let project = TempDir::new().unwrap();
    let catalogue = CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap();

    // Asking for the user's copy must not delete the project one.
    assert!(
        catalogue
            .remove_at("shared", Some(ExtensionScope::User), Some(working.path()))
            .unwrap()
    );
    assert!(
        working
            .path()
            .join(".cac")
            .join("commands")
            .join("shared.md")
            .exists()
    );
    // The project copy is gone once the project scope is named.
    assert!(
        catalogue
            .remove_at(
                "shared",
                Some(ExtensionScope::Project),
                Some(working.path())
            )
            .unwrap()
    );
    assert!(
        !working
            .path()
            .join(".cac")
            .join("commands")
            .join("shared.md")
            .exists()
    );
    assert!(matches!(
        catalogue.remove_at(
            "shared",
            Some(ExtensionScope::Project),
            Some(working.path())
        ),
        Err(ExtensionError::NotFound(_))
    ));
    // Sources maintained by others refuse removal.
    assert!(matches!(
        catalogue.remove_at(
            "shared",
            Some(ExtensionScope::Plugin(
                skill_command_contracts::PluginScope::User
            )),
            None
        ),
        Err(ExtensionError::Unsupported(_))
    ));
}

struct Fixed;

impl CommandProvider for Fixed {
    fn list(&self) -> Result<Vec<skill_command_contracts::CommandSummary>, ExtensionError> {
        Ok(vec![skill_command_contracts::CommandSummary {
            name: "fixed".into(),
            description: String::new(),
            scope: ExtensionScope::Additional,
            path: "fixed".into(),
            fields: Default::default(),
        }])
    }

    fn get(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::CommandDefinition, ExtensionError> {
        if name != "shared" {
            return Err(ExtensionError::NotFound(name.into()));
        }
        Ok(skill_command_contracts::CommandDefinition {
            summary: skill_command_contracts::CommandSummary {
                name: "shared".into(),
                description: String::new(),
                scope: ExtensionScope::Additional,
                path: "fixed".into(),
                fields: Default::default(),
            },
            content: "From the additional source.".into(),
            directory: Default::default(),
        })
    }

    fn scope(&self) -> ExtensionScope {
        ExtensionScope::Additional
    }
}

#[test]
fn scope_decides_between_providers_and_priority_breaks_ties() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "shared.md", "", "User.");
    let catalogue = CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap();
    // Additional ranks above User, so the fixed provider's asset wins the name.
    catalogue.register_provider(Arc::new(Fixed));
    assert_eq!(
        catalogue.get("shared").unwrap().summary.scope,
        ExtensionScope::Additional
    );
    // A provider that ignores the directory still answers through `_at`.
    assert_eq!(
        FileSystemCommandProvider::user(user.path())
            .list_at(Some(Path::new("/nowhere")))
            .unwrap()
            .len(),
        1
    );
}
