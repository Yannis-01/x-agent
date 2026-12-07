//! 注入给模型的清单遵循的规则：只列模型可以调用的扩展、描述的长度、总预算。

use codeagent_plugin_command_management::{CommandCatalog, CommandConfig};
use codeagent_plugin_extension_context::{
    Entry, MAX_LISTING_DESC_CHARS, MIN_LISTING_DESC_CHARS, apply_budget, collect, describe, render,
    total_budget_chars,
};
use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService, SkillState};
use std::{fs, path::Path};
use tempfile::TempDir;

fn skill(root: &Path, name: &str, frontmatter: &str) {
    let directory = root.join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\n{frontmatter}---\nBody.\n"),
    )
    .unwrap();
}

fn command(root: &Path, name: &str, frontmatter: &str) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join(format!("{name}.md")),
        format!("---\n{frontmatter}---\nBody.\n"),
    )
    .unwrap();
}

struct Catalogues {
    _user: TempDir,
    _project: TempDir,
    skills: SkillCatalogService,
    commands: CommandCatalogService,
}

fn catalogues() -> Catalogues {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    skill(
        &user.path().join("skills"),
        "open",
        "description: Open to everyone.\n",
    );
    skill(
        &user.path().join("skills"),
        "brief",
        "description: Only a name for the model.\n",
    );
    skill(
        &user.path().join("skills"),
        "mine",
        "description: Mine alone.\n",
    );
    skill(
        &user.path().join("skills"),
        "manual",
        "description: Called by hand.\ndisable-model-invocation: true\n",
    );
    command(
        &user.path().join("commands"),
        "deploy",
        "description: Ship it.\n",
    );
    command(
        &user.path().join("commands"),
        "secret",
        "description: Not for the model.\nhide-from-slash-command-tool: true\n",
    );
    let skills = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(
            user.path().join("skills"),
            project.path(),
        ))
        .unwrap(),
    );
    let commands = CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(
            user.path().join("commands"),
            project.path(),
        ))
        .unwrap(),
    );
    skills.set_state("brief", SkillState::NameOnly).unwrap();
    skills.set_state("mine", SkillState::UserOnly).unwrap();
    Catalogues {
        _user: user,
        _project: project,
        skills,
        commands,
    }
}

const PLENTY: usize = 100_000;

fn names(entries: &[Entry]) -> Vec<String> {
    entries.iter().map(|entry| entry.name.clone()).collect()
}

#[test]
fn only_what_the_model_may_call_is_listed() {
    let catalogues = catalogues();
    let entries = collect(
        Some(&catalogues.skills),
        Some(&catalogues.commands),
        None,
        PLENTY,
    );
    assert_eq!(names(&entries), ["brief", "deploy", "open"]);
    // A skill in the `name-only` state appears with its name alone.
    let brief = entries.iter().find(|entry| entry.name == "brief").unwrap();
    assert!(brief.name_only);
    assert!(brief.description.is_empty());
    let text = render(&entries);
    assert!(text.contains("- `/brief`\n"), "{text}");
    assert!(text.contains("- `/deploy`: Ship it.\n"), "{text}");
    assert!(text.contains("- `/open`: Open to everyone.\n"), "{text}");
    for hidden in ["mine", "manual", "secret"] {
        assert!(
            !text.contains(hidden),
            "{hidden} is hidden from the model: {text}"
        );
    }
}

#[test]
fn a_description_is_capped_and_carries_the_usage_hint() {
    let long = "x".repeat(MAX_LISTING_DESC_CHARS + 50);
    let description = describe(&long, None);
    assert_eq!(description.chars().count(), MAX_LISTING_DESC_CHARS);
    assert!(description.ends_with('…'));

    // The usage hint follows the description and shares the same cap.
    let combined = describe("Short.", Some("Use it for deployments."));
    assert_eq!(combined, "Short. Use it for deployments.");
    let hinted = describe(&"x".repeat(200), Some("Use it rarely."));
    assert!(hinted.ends_with("Use it rarely."), "{hinted}");
    assert_eq!(hinted.chars().count(), 215);
    // A hint that is already part of the description is not repeated.
    assert_eq!(
        describe("Deploy. Use it rarely.", Some("Use it rarely.")),
        "Deploy. Use it rarely."
    );
    // The description comes first; when it uses up the whole cap the hint is
    // cut off, as both share one limit.
    let swamped = describe(&long, Some("Use it rarely."));
    assert_eq!(swamped.chars().count(), MAX_LISTING_DESC_CHARS);
    assert!(!swamped.contains("Use it rarely."));
}

#[test]
fn the_total_budget_is_a_share_of_the_context_window() {
    assert_eq!(total_budget_chars(200_000, 0.01), 2_000);
    assert_eq!(total_budget_chars(0, 0.01), 0);
    // The configured share replaces the default one.
    assert_eq!(total_budget_chars(200_000, 0.02), 4_000);
    assert_eq!(total_budget_chars(200_000, 0.0), 2_000);
}

#[test]
fn descriptions_are_shortened_and_finally_reduced_to_names() {
    let long = "y".repeat(60);
    let entry = |description: &str| Entry {
        name: "a".into(),
        description: description.to_owned(),
        bundled: false,
        name_only: false,
    };
    // Enough budget: descriptions stay as they are.
    let mut entries = vec![entry("Twelve chars"), entry("Another twelve")];
    apply_budget(&mut entries, 100);
    assert_eq!(entries[0].description, "Twelve chars");

    // A smaller budget is shared out and truncates every description: fifty
    // characters each, forty-nine of the text and the ellipsis.
    let mut tight = vec![entry(&long), entry(&long)];
    apply_budget(&mut tight, 100);
    assert_eq!(tight[0].description.chars().count(), 50);
    assert!(tight[0].description.ends_with('…'));

    // Less than the minimum per description: names only.
    let mut starved = vec![entry(&long), entry(&long)];
    apply_budget(&mut starved, MIN_LISTING_DESC_CHARS * 2 - 1);
    assert!(starved.iter().all(|entry| entry.description.is_empty()));

    // Bundled entries keep their full description and do not take a share.
    let mut mixed = vec![
        Entry {
            bundled: true,
            ..entry("A bundled description that is quite long indeed")
        },
        entry("Twelve chars"),
    ];
    apply_budget(&mut mixed, 200);
    assert_eq!(
        mixed[0].description,
        "A bundled description that is quite long indeed"
    );
    assert_eq!(mixed[1].description, "Twelve chars");
}

#[test]
fn without_a_registry_a_command_wins_a_name_shared_with_a_skill() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    skill(
        &user.path().join("skills"),
        "deploy",
        "description: The skill.\n",
    );
    command(
        &user.path().join("commands"),
        "deploy",
        "description: The command.\n",
    );
    let skills = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(
            user.path().join("skills"),
            project.path(),
        ))
        .unwrap(),
    );
    let commands = CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(
            user.path().join("commands"),
            project.path(),
        ))
        .unwrap(),
    );
    let entries = collect(Some(&skills), Some(&commands), None, PLENTY);
    assert_eq!(names(&entries), ["deploy"]);
    assert_eq!(entries[0].description, "The command.");
}

#[test]
fn a_small_context_window_reduces_the_listing_to_names() {
    let catalogues = catalogues();
    let entries = collect(
        Some(&catalogues.skills),
        Some(&catalogues.commands),
        None,
        total_budget_chars(1_000, 0.01),
    );
    assert!(
        entries.iter().all(|entry| entry.description.is_empty()),
        "{entries:?}"
    );
    let text = render(&entries);
    assert!(text.contains("- `/open`\n"), "{text}");
}

#[test]
fn the_listing_ends_up_in_the_request_with_descriptions() {
    let catalogues = catalogues();
    let entries = collect(
        Some(&catalogues.skills),
        Some(&catalogues.commands),
        None,
        total_budget_chars(200_000, 0.01),
    );
    let text = render(&entries);
    assert!(text.contains("`/open`: Open to everyone."), "{text}");
    assert!(text.contains("`/deploy`: Ship it."), "{text}");
}
