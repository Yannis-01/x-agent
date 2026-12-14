//! 工具限制的登记与匹配：一条限制适用于哪一次运行，什么时候失效。
//!
//! 登记表是整个进程共用的一份，所以每个测试使用自己的会话名称。

use skill_command_contracts::tool_policy::{
    Scope, disallowed_tools, permission_rules, queue_permission_rules, restrict,
    take_permission_rules, tool_names,
};
use std::collections::BTreeSet;

fn written(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|entry| (*entry).to_owned()).collect()
}

fn set(entries: &[&str]) -> BTreeSet<String> {
    entries.iter().map(|entry| (*entry).to_owned()).collect()
}

#[test]
fn only_plain_tool_names_can_be_restricted() {
    assert_eq!(
        tool_names(&written(&["Bash", " Write ", "Bash"])),
        set(&["Bash", "Write"])
    );
    // The tool list carries names only, so a condition on the arguments of a
    // call cannot be told apart and is not restricted.
    assert_eq!(
        tool_names(&written(&["Bash(git status)", "Read(", ""])),
        set(&[])
    );
}

#[test]
fn a_restriction_for_the_next_run_applies_to_the_run_that_starts_after_it() {
    restrict("next-run", Scope::NextRun, &written(&["Bash"]));
    assert_eq!(disallowed_tools("next-run", "run-1"), set(&["Bash"]));
    // The run after it is an ordinary prompt again.
    assert_eq!(disallowed_tools("next-run", "run-2"), set(&[]));
    assert_eq!(disallowed_tools("next-run", "run-2"), set(&[]));
}

#[test]
fn a_restriction_for_the_next_run_skips_the_run_already_in_progress() {
    // A run is in progress in this session when the user invokes the asset.
    assert_eq!(disallowed_tools("queued", "run-a"), set(&[]));
    restrict("queued", Scope::NextRun, &written(&["Bash"]));
    // The run in progress keeps all of its tools.
    assert_eq!(disallowed_tools("queued", "run-a"), set(&[]));
    assert_eq!(disallowed_tools("queued", "run-a"), set(&[]));
    // The queued submission starts as the next run.
    assert_eq!(disallowed_tools("queued", "run-b"), set(&["Bash"]));
    assert_eq!(disallowed_tools("queued", "run-c"), set(&[]));
}

#[test]
fn a_restriction_for_the_current_run_applies_to_the_rest_of_that_run() {
    assert_eq!(disallowed_tools("current-run", "run-a"), set(&[]));
    restrict("current-run", Scope::CurrentRun, &written(&["Bash"]));
    assert_eq!(disallowed_tools("current-run", "run-a"), set(&["Bash"]));
    assert_eq!(disallowed_tools("current-run", "run-a"), set(&["Bash"]));
    assert_eq!(disallowed_tools("current-run", "run-b"), set(&[]));
}

#[test]
fn a_restriction_for_a_run_that_was_never_seen_is_dropped() {
    // No request of this session went by, so there is no current run that the
    // restriction could belong to.
    restrict("no-current-run", Scope::CurrentRun, &written(&["Bash"]));
    assert_eq!(disallowed_tools("no-current-run", "run-a"), set(&[]));
}

#[test]
fn restrictions_accumulate_within_a_session_and_stay_out_of_others() {
    restrict("mixed", Scope::NextRun, &written(&["Bash"]));
    restrict("mixed", Scope::NextRun, &written(&["Write"]));
    assert_eq!(disallowed_tools("mixed", "run-1"), set(&["Bash", "Write"]));
    assert_eq!(disallowed_tools("mixed-other", "run-1"), set(&[]));
}

#[test]
fn a_declaration_without_a_restricted_name_restricts_nothing() {
    restrict("empty", Scope::NextRun, &written(&["Bash(rm -rf *)", " "]));
    restrict("empty", Scope::NextRun, &[]);
    assert_eq!(disallowed_tools("empty", "run-1"), set(&[]));
}

#[test]
fn only_entries_with_an_argument_condition_become_deny_rules() {
    let (allow, deny) = permission_rules(
        &written(&["Read", "Bash(git status)"]),
        &written(&["Bash", "Read(secret.txt)", "Edit(a b)"]),
    );
    // Everything allowed is handed over, and so is every disallowed entry that
    // the tool list cannot tell apart; bare names are already removed there.
    assert_eq!(allow, written(&["Read", "Bash(git status)"]));
    assert_eq!(deny, written(&["Read(secret.txt)", "Edit(a b)"]));
}

#[test]
fn queued_rules_belong_to_the_run_that_starts_after_them() {
    // A run is in progress in this session when the user invokes the asset.
    assert_eq!(disallowed_tools("queued-rules", "run-a"), set(&[]));
    queue_permission_rules("queued-rules", written(&["Read"]), written(&["Bash(rm:*)"]));
    // The run in progress does not take them.
    assert_eq!(
        take_permission_rules("queued-rules", "run-a"),
        (Vec::new(), Vec::new())
    );
    // The next run takes them, and only once.
    assert_eq!(
        take_permission_rules("queued-rules", "run-b"),
        (written(&["Read"]), written(&["Bash(rm:*)"]))
    );
    assert_eq!(
        take_permission_rules("queued-rules", "run-c"),
        (Vec::new(), Vec::new())
    );
}

#[test]
fn queued_rules_of_one_session_stay_out_of_another() {
    queue_permission_rules("rules-here", written(&["Read"]), vec![]);
    assert_eq!(
        take_permission_rules("rules-elsewhere", "run-1"),
        (Vec::new(), Vec::new())
    );
    assert_eq!(
        take_permission_rules("rules-here", "run-1"),
        (written(&["Read"]), Vec::new())
    );
}

#[test]
fn nothing_is_queued_without_rules_or_a_session() {
    queue_permission_rules("", written(&["Read"]), vec![]);
    queue_permission_rules("empty-rules", vec![], vec![]);
    assert_eq!(take_permission_rules("", "run-1"), (Vec::new(), Vec::new()));
    assert_eq!(
        take_permission_rules("empty-rules", "run-1"),
        (Vec::new(), Vec::new())
    );
}
