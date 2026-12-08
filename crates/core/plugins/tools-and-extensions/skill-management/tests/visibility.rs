//! 技能的可见性状态、调用控制字段、按工作目录扫描、命名空间和来源锁定。

use codeagent_plugin_skill_management::{FileSystemSkillProvider, SkillCatalog, SkillConfig};
use skill_command_contracts::{
    Caller, ExtensionError, ExtensionScope, PluginScope, RunContext, Shell, SkillCatalogBackend,
    SkillCatalogService, SkillDefinition, SkillFields, SkillProvider, SkillState, SkillSummary,
};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;

fn write_skill(root: &Path, name: &str, frontmatter: &str, body: &str) {
    let directory = root.join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\n{frontmatter}---\n{body}\n"),
    )
    .unwrap();
}

fn new_catalogue(user: &Path, project: &Path, state: &Path) -> SkillCatalog {
    SkillCatalog::load(&SkillConfig {
        user_root: user.to_owned(),
        project_root: project.to_owned(),
        additional_root: None,
        state_path: Some(state.to_owned()),
        max_file_bytes: 64 * 1024,
    })
    .unwrap()
}

fn names(catalogue: &SkillCatalog, directory: Option<&Path>) -> Vec<String> {
    catalogue
        .list_at(directory)
        .unwrap()
        .into_iter()
        .map(|skill| skill.name)
        .collect()
}

#[test]
fn every_state_is_persisted_and_read_back() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("state").join("skills.json");
    for name in ["alpha", "beta", "gamma"] {
        write_skill(user.path(), name, "description: demo\n", "Body.");
    }
    let catalogue = new_catalogue(user.path(), project.path(), &state);
    catalogue.set_state("alpha", SkillState::NameOnly).unwrap();
    catalogue.set_state("beta", SkillState::UserOnly).unwrap();
    catalogue.set_state("gamma", SkillState::Off).unwrap();
    let states: Vec<_> = catalogue
        .list()
        .unwrap()
        .into_iter()
        .map(|skill| (skill.name, skill.state))
        .collect();
    assert_eq!(
        states,
        [
            ("alpha".to_owned(), SkillState::NameOnly),
            ("beta".to_owned(), SkillState::UserOnly),
            ("gamma".to_owned(), SkillState::Off),
        ]
    );
    // A fresh catalogue over the same state file reads back what was committed.
    let reloaded = new_catalogue(user.path(), project.path(), &state);
    assert_eq!(
        reloaded.get("beta").unwrap().summary.state,
        SkillState::UserOnly
    );
    // `on` is the default, so it is not written to the file.
    reloaded.set_state("gamma", SkillState::On).unwrap();
    assert_eq!(reloaded.get("gamma").unwrap().summary.state, SkillState::On);
}

#[test]
fn the_first_version_of_the_state_file_still_reads() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "legacy", "description: demo\n", "Body.");
    let state = user.path().join("skills.json");
    fs::write(&state, r#"{"version":1,"disabled":["legacy","missing"]}"#).unwrap();
    let catalogue = new_catalogue(user.path(), project.path(), &state);
    assert_eq!(
        catalogue.get("legacy").unwrap().summary.state,
        SkillState::Off
    );
    // The next write upgrades the file to the second version.
    catalogue.set_state("legacy", SkillState::NameOnly).unwrap();
    let written = fs::read_to_string(&state).unwrap();
    assert!(written.contains(r#""version":2"#), "{written}");
    assert!(written.contains(r#""legacy":"name-only""#), "{written}");
}

#[test]
fn user_only_refuses_the_model_and_off_refuses_everyone() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("skills.json");
    for name in ["open", "mine", "closed"] {
        write_skill(user.path(), name, "description: demo\n", "Body.");
    }
    let catalogue = Arc::new(SkillCatalogService::new(new_catalogue(
        user.path(),
        project.path(),
        &state,
    )));
    catalogue.set_state("mine", SkillState::UserOnly).unwrap();
    catalogue.set_state("closed", SkillState::Off).unwrap();

    assert!(catalogue.load_for("open", Caller::Model, None).is_ok());
    assert!(catalogue.load_for("mine", Caller::User, None).is_ok());
    let refused = catalogue.load_for("mine", Caller::Model, None).unwrap_err();
    assert!(
        matches!(&refused, ExtensionError::NotInvocable(name, "model") if name == "mine"),
        "{refused:?}"
    );
    for caller in [Caller::User, Caller::Model] {
        let refused = catalogue.load_for("closed", caller, None).unwrap_err();
        assert!(
            matches!(refused, ExtensionError::Disabled(_)),
            "{refused:?}"
        );
    }
    let summary = catalogue.list().unwrap();
    assert!(
        summary
            .iter()
            .all(|skill| skill.state != SkillState::On || skill.name == "open")
    );
}

#[test]
fn the_calling_switches_in_the_file_are_honoured() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("skills.json");
    write_skill(
        user.path(),
        "hidden",
        "description: demo\nuser-invocable: false\n",
        "Body.",
    );
    write_skill(
        user.path(),
        "manual",
        "description: demo\ndisable-model-invocation: true\n",
        "Body.",
    );
    let catalogue = SkillCatalogService::new(new_catalogue(user.path(), project.path(), &state));

    // `user-invocable: false`: the model may call it, the user may not, and it
    // is not offered as a slash command.
    assert!(catalogue.load_for("hidden", Caller::Model, None).is_ok());
    assert!(matches!(
        catalogue.load_for("hidden", Caller::User, None),
        Err(ExtensionError::NotInvocable(_, _))
    ));
    let hidden = catalogue.get("hidden").unwrap().summary;
    assert!(!hidden.invocable_by_user());
    assert!(hidden.listed_for_model());

    // `disable-model-invocation: true` only hides the skill from the listing;
    // an explicit call by name is still answered, as the design states.
    let manual = catalogue.get("manual").unwrap().summary;
    assert!(!manual.listed_for_model());
    assert!(manual.invocable_by_user());
    assert!(catalogue.load_for("manual", Caller::Model, None).is_ok());
}

#[test]
fn the_policy_fields_of_a_skill_are_parsed() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("skills.json");
    write_skill(
        user.path(),
        "review",
        "description: Review\nwhen-to-use: before a merge\nargument-hint: \"[branch]\"\n\
         arguments: branch severity\nmodel: default\neffort: high\ncontext: fork\nagent: reviewer\n\
         allowed-tools: Read, Grep\nshell: powershell\npaths:\n  - \"src/**/*.rs\"\n",
        "Review $branch with $severity.",
    );
    let catalogue = new_catalogue(user.path(), project.path(), &state);
    let skill = catalogue.get("review").unwrap();
    assert_eq!(skill.summary.when_to_use.as_deref(), Some("before a merge"));
    assert_eq!(skill.directory, user.path().join("review"));
    let policy = &skill.summary.fields.policy;
    assert_eq!(policy.argument_hint.as_deref(), Some("[branch]"));
    assert_eq!(policy.arguments, ["branch", "severity"]);
    assert_eq!(policy.model.as_deref(), Some("default"));
    assert_eq!(policy.effort.as_deref(), Some("high"));
    assert_eq!(policy.context, RunContext::Fork);
    assert_eq!(policy.agent.as_deref(), Some("reviewer"));
    assert_eq!(policy.allowed_tools, ["Read", "Grep"]);
    assert_eq!(policy.shell, Some(Shell::PowerShell));
    assert_eq!(skill.summary.fields.paths, ["src/**/*.rs"]);
    // An invalid value falls back to the default instead of hiding the skill.
    write_skill(
        user.path(),
        "broken",
        "description: demo\ncontext: sideways\nshell: zsh\npaths: \"a[0\"\n",
        "Body.",
    );
    let broken = catalogue.get("broken").unwrap().summary;
    assert_eq!(broken.fields.policy.context, RunContext::Inline);
    assert_eq!(broken.fields.policy.shell, None);
    assert!(broken.fields.paths.is_empty());
}

#[test]
fn project_skills_follow_the_directory_of_the_request() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("skills.json");
    let first = project.path().join("first");
    let second = project.path().join("second");
    write_skill(
        &first.join(".cac").join("skills"),
        "shared",
        "description: first\n",
        "First.",
    );
    write_skill(
        &first.join(".cac").join("skills"),
        "only-first",
        "description: demo\n",
        "Body.",
    );
    write_skill(
        &second.join(".cac").join("skills"),
        "shared",
        "description: second\n",
        "Second.",
    );
    write_skill(
        &second.join(".cac").join("skills"),
        "only-second",
        "description: demo\n",
        "Body.",
    );
    write_skill(user.path(), "shared", "description: user\n", "User.");
    let catalogue = new_catalogue(user.path(), user.path(), &state);

    assert_eq!(names(&catalogue, Some(&first)), ["only-first", "shared"]);
    assert_eq!(names(&catalogue, Some(&second)), ["only-second", "shared"]);
    // A project skill covers a same-named user skill, whichever project it is.
    assert_eq!(
        catalogue.get_at("shared", Some(&first)).unwrap().content,
        "First."
    );
    assert_eq!(
        catalogue.get_at("shared", Some(&second)).unwrap().content,
        "Second."
    );
    // Without a directory the configured project root is used, which has no skills.
    assert_eq!(names(&catalogue, None), ["shared"]);
    assert_eq!(catalogue.get_at("shared", None).unwrap().content, "User.");
    // Removing addresses the copy in the request's directory.
    assert!(
        catalogue
            .remove_in_scope_at("shared", ExtensionScope::Project, Some(&first))
            .unwrap()
    );
    assert!(
        !first
            .join(".cac")
            .join("skills")
            .join("shared")
            .join("SKILL.md")
            .exists()
    );
    assert!(
        second
            .join(".cac")
            .join("skills")
            .join("shared")
            .join("SKILL.md")
            .exists()
    );
}

#[test]
fn skills_in_subdirectories_get_a_namespace() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("skills.json");
    // A directory with its own SKILL.md is one skill: its subdirectories are not
    // searched for more skills.
    fs::create_dir_all(user.path().join("team")).unwrap();
    fs::write(
        user.path().join("team").join("SKILL.md"),
        "---\nname: team\ndescription: A team.\n---\nTeam.\n",
    )
    .unwrap();
    fs::create_dir_all(user.path().join("team").join("references")).unwrap();
    fs::write(
        user.path().join("team").join("references").join("SKILL.md"),
        "---\n---\nNot a skill.\n",
    )
    .unwrap();
    // A directory without a SKILL.md is a namespace.
    fs::create_dir_all(user.path().join("docs").join("api")).unwrap();
    fs::write(
        user.path().join("docs").join("api").join("SKILL.md"),
        "---\ndescription: The API.\n---\nDocument the API.\n",
    )
    .unwrap();
    fs::write(
        user.path().join("docs").join("style.md"),
        "---\ndescription: Style.\n---\nWrite with style.\n",
    )
    .unwrap();
    let catalogue = new_catalogue(user.path(), project.path(), &state);
    let listed = names(&catalogue, None);
    assert_eq!(listed, ["docs:api", "docs:style", "team"], "{listed:?}");
    let nested = catalogue.get("docs:api").unwrap();
    assert_eq!(nested.summary.description, "The API.");
    assert_eq!(nested.directory, user.path().join("docs").join("api"));
    // A nested skill is removed together with its directory.
    assert!(
        catalogue
            .remove_in_scope_at("docs:api", ExtensionScope::User, None)
            .unwrap()
    );
    assert!(!user.path().join("docs").join("api").exists());
    assert!(user.path().join("docs").join("style.md").exists());
}

struct PluginSkill {
    scope: ExtensionScope,
}

impl SkillProvider for PluginSkill {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(vec![SkillSummary {
            name: "review".into(),
            description: "from a plugin".into(),
            when_to_use: None,
            version: None,
            scope: self.scope,
            state: SkillState::On,
            path: "plugin:reviewer".into(),
            is_bundle: false,
            fields: SkillFields::default(),
        }])
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        if name != "review" {
            return Err(ExtensionError::NotFound(name.into()));
        }
        Ok(SkillDefinition {
            summary: self.list()?.remove(0),
            content: "Plugin body.".into(),
            directory: Default::default(),
        })
    }

    fn scope(&self) -> ExtensionScope {
        self.scope
    }
}

#[test]
fn assets_from_a_plugin_are_locked() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("skills.json");
    write_skill(user.path(), "review", "description: mine\n", "Mine.");
    let catalogue = new_catalogue(user.path(), project.path(), &state);
    catalogue.register_provider(Arc::new(PluginSkill {
        scope: ExtensionScope::Plugin(PluginScope::User),
    }));

    // The plugin's asset covers the file with the same name, whatever the order
    // of registration.
    assert_eq!(catalogue.get("review").unwrap().content, "Plugin body.");
    assert_eq!(
        catalogue.get("review").unwrap().summary.scope,
        ExtensionScope::Plugin(PluginScope::User)
    );
    assert!(matches!(
        catalogue.set_state("review", SkillState::Off),
        Err(ExtensionError::Locked(_))
    ));
    assert!(matches!(
        catalogue.remove_in_scope_at("review", ExtensionScope::Plugin(PluginScope::User), None),
        Err(ExtensionError::Unsupported(_))
    ));
    // The file underneath is still there and can be addressed by its own scope.
    assert_eq!(
        catalogue
            .get_in_scope_at("review", ExtensionScope::User, None)
            .unwrap()
            .content,
        "Mine."
    );
    // A plugin's assets carry the plugin's namespace in their name.
    assert_eq!(
        skill_command_contracts::namespaced("reviewer", "review"),
        "reviewer:review"
    );
}

#[test]
fn a_fixed_provider_still_answers_the_directory_aware_methods() {
    let user = TempDir::new().unwrap();
    write_skill(user.path(), "anywhere", "description: demo\n", "Body.");
    // A provider that does not look at the directory keeps working through the
    // `_at` methods: they fall back to the plain ones.
    let listed = FileSystemSkillProvider::user(user.path())
        .list_at(Some(Path::new("/nowhere")))
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "anywhere");
    assert_eq!(listed[0].scope, ExtensionScope::User);
}
