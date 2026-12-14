//! 命令定义钩子的规则：字段在 JSON 里的写法、命令名称的整理，以及把钩子返回的
//! 清单解释成对现有命令的修改。

use skill_command_contracts::{HookCommand, hook_command_name, plan_command_edits};
use std::collections::{BTreeMap, BTreeSet};

fn command(name: &str, description: &str) -> HookCommand {
    HookCommand {
        name: name.to_owned(),
        description: description.to_owned(),
        prompt: String::new(),
    }
}

fn added(name: &str, description: &str, prompt: &str) -> HookCommand {
    HookCommand {
        name: name.to_owned(),
        description: description.to_owned(),
        prompt: prompt.to_owned(),
    }
}

#[test]
fn a_command_is_written_in_json_the_way_the_hook_always_received_it() {
    let written = serde_json::to_value(command("build", "Build project")).unwrap();
    assert_eq!(
        written,
        serde_json::json!({ "name": "build", "description": "Build project", "prompt": "" })
    );
    // A hook that adds a command gives its name, its description and its body.
    let read: HookCommand = serde_json::from_value(serde_json::json!({
        "name": "build",
        "description": "Build project",
        "prompt": "Run the build."
    }))
    .unwrap();
    assert_eq!(read, added("build", "Build project", "Run the build."));
}

#[test]
fn a_name_loses_its_surrounding_space_and_one_leading_slash() {
    assert_eq!(hook_command_name("build").as_deref(), Some("build"));
    assert_eq!(hook_command_name("  /build ").as_deref(), Some("build"));
    assert_eq!(hook_command_name("/team:fix").as_deref(), Some("team:fix"));
    // An empty name, a name with a space in it and a bare slash are not commands.
    assert_eq!(hook_command_name(""), None);
    assert_eq!(hook_command_name("/"), None);
    assert_eq!(hook_command_name("my command"), None);
    assert_eq!(hook_command_name("//build"), None);
}

#[test]
fn the_returned_list_describes_a_changed_description_a_removal_and_an_addition() {
    let current = [command("build", "Build"), command("deploy", "Deploy")];
    let returned = [
        command("build", "Build the project"),
        added("/greet", "Greet someone", "Hello $ARGUMENTS"),
        added("ship", "Ship it", "Ship the project."),
    ];
    let edits = plan_command_edits(&current, &returned);
    assert_eq!(
        edits.descriptions,
        BTreeMap::from([("build".to_owned(), "Build the project".to_owned())])
    );
    // `deploy` is missing from the returned list, so it is removed.
    assert_eq!(edits.removed, BTreeSet::from(["deploy".to_owned()]));
    assert_eq!(
        edits.added,
        [
            added("greet", "Greet someone", "Hello $ARGUMENTS"),
            added("ship", "Ship it", "Ship the project."),
        ]
    );
}

#[test]
fn the_same_list_back_changes_nothing() {
    let current = [command("build", "Build"), command("deploy", "Deploy")];
    let edits = plan_command_edits(&current, &current);
    assert!(edits.is_empty(), "{edits:?}");
    // Nor does an empty answer on an empty catalogue.
    assert!(plan_command_edits(&[], &[]).is_empty());
}

#[test]
fn an_existing_command_keeps_its_body_when_the_hook_gives_it_a_new_one() {
    let current = [command("build", "Build")];
    // The name is the one of an existing command, so the entry changes that
    // command's description and nothing else.
    let returned = [added("build", "Build", "A different body.")];
    let edits = plan_command_edits(&current, &returned);
    assert!(edits.added.is_empty(), "{edits:?}");
    assert!(edits.removed.is_empty(), "{edits:?}");
    // The description is the same as before, so nothing is recorded.
    assert!(edits.descriptions.is_empty(), "{edits:?}");
}

#[test]
fn the_first_entry_for_a_name_is_the_one_that_counts() {
    let current = [command("build", "Build")];
    let returned = [
        added("greet", "First", "Hello."),
        added("greet", "Second", "Goodbye."),
        command("build", "First description"),
        command("build", "Second description"),
    ];
    let edits = plan_command_edits(&current, &returned);
    assert_eq!(edits.added, [added("greet", "First", "Hello.")]);
    assert_eq!(
        edits.descriptions,
        BTreeMap::from([("build".to_owned(), "First description".to_owned())])
    );
}

#[test]
fn an_entry_that_cannot_be_a_command_is_ignored() {
    let current = [command("build", "Build")];
    let returned = [
        command("build", "build description"),
        added("my command", "Has a space", "Hello."),
        added("/greet", "No body", "   "),
        HookCommand::default(),
    ];
    let edits = plan_command_edits(&current, &returned);
    assert!(edits.added.is_empty(), "{edits:?}");
    // `build` is still there, so it is not removed by the unusable entries.
    assert!(edits.removed.is_empty(), "{edits:?}");
}
