use super::*;
use permission_contracts::ManagePermissionExemptTools;

fn source(value: &str) -> ToolSourceId {
    ToolSourceId::new(value).expect("source id")
}

fn name(value: &str) -> ToolName {
    ToolName::new(value).expect("tool name")
}

#[test]
fn unregistered_source_is_not_exempt() {
    let registry = ExemptToolRegistry::new();
    assert!(!registry.is_exempt(&source("codeagent/other"), &name("Read")));
}

#[test]
fn whole_source_registration_exempts_every_tool_from_it() {
    let registry = ExemptToolRegistry::new();
    registry.register(source("codeagent/ask-user"), None);
    assert!(registry.is_exempt(&source("codeagent/ask-user"), &name("AskUserQuestion")));
    assert!(registry.is_exempt(&source("codeagent/ask-user"), &name("AnythingElse")));
    assert!(!registry.is_exempt(&source("codeagent/other"), &name("AskUserQuestion")));
}

#[test]
fn named_registration_exempts_only_listed_tools() {
    let registry = ExemptToolRegistry::new();
    registry.register(source("codeagent/team"), Some(vec![name("TaskCreate")]));
    assert!(registry.is_exempt(&source("codeagent/team"), &name("TaskCreate")));
    assert!(!registry.is_exempt(&source("codeagent/team"), &name("TaskUpdate")));
}

#[test]
fn unregister_removes_only_that_registration() {
    let registry = ExemptToolRegistry::new();
    let first = registry.register(source("codeagent/a"), None);
    let _second = registry.register(source("codeagent/b"), None);
    registry.unregister(&first);
    assert!(!registry.is_exempt(&source("codeagent/a"), &name("Read")));
    assert!(registry.is_exempt(&source("codeagent/b"), &name("Read")));
}

#[test]
fn registering_same_source_twice_keeps_both_until_both_are_unregistered() {
    let registry = ExemptToolRegistry::new();
    let first = registry.register(source("codeagent/a"), Some(vec![name("Read")]));
    let second = registry.register(source("codeagent/a"), Some(vec![name("Write")]));
    assert!(registry.is_exempt(&source("codeagent/a"), &name("Read")));
    assert!(registry.is_exempt(&source("codeagent/a"), &name("Write")));
    registry.unregister(&first);
    assert!(!registry.is_exempt(&source("codeagent/a"), &name("Read")));
    assert!(registry.is_exempt(&source("codeagent/a"), &name("Write")));
    registry.unregister(&second);
    assert!(!registry.is_exempt(&source("codeagent/a"), &name("Write")));
}
