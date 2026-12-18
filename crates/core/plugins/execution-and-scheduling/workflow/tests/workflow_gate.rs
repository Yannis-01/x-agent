//! 放行门控的集成测试：命名、规则命中、审批与替换检测。

use codeagent_plugin_execution_plans::workflow::gate::{
    ApprovalPort, GateDecision, ScriptIdentity, ScriptRule, decide, unchanged,
};

struct FakeApproval {
    answer: Result<bool, String>,
}

impl ApprovalPort for FakeApproval {
    fn ask(&self, _identity: &ScriptIdentity) -> Result<bool, String> {
        self.answer.clone()
    }
}

fn identity(path: &str, hash: &str) -> ScriptIdentity {
    ScriptIdentity::new(path, hash)
}

#[test]
fn named_scripts_are_allowed_without_approval() {
    let script = identity("demo.js", "h1");
    assert_eq!(decide(true, &[], &script, None), GateDecision::Allow);
}

#[test]
fn rules_bind_path_and_hash_together() {
    let rule = ScriptRule::new("demo.js", "h1");
    assert!(rule.allows(&identity("demo.js", "h1")));
    assert!(
        !rule.allows(&identity("demo.js", "h2")),
        "same path with changed content is not the reviewed script"
    );
    assert!(!rule.allows(&identity("other.js", "h1")));
}

#[test]
fn matching_rules_allow_without_asking() {
    let script = identity("demo.js", "h1");
    let rules = [ScriptRule::new("demo.js", "h1")];
    assert_eq!(decide(false, &rules, &script, None), GateDecision::Allow);
}

#[test]
fn unnamed_scripts_without_approval_are_denied() {
    let script = identity("demo.js", "h1");
    assert_eq!(decide(false, &[], &script, None), GateDecision::Deny);
}

#[test]
fn approval_decides_the_rest() {
    let script = identity("demo.js", "h1");
    let allow = FakeApproval { answer: Ok(true) };
    let deny = FakeApproval { answer: Ok(false) };
    let unavailable = FakeApproval {
        answer: Err("no approver".to_owned()),
    };
    assert_eq!(
        decide(false, &[], &script, Some(&allow)),
        GateDecision::Allow
    );
    assert_eq!(decide(false, &[], &script, Some(&deny)), GateDecision::Deny);
    assert_eq!(
        decide(false, &[], &script, Some(&unavailable)),
        GateDecision::Deny,
        "an unavailable approver must not default to allow"
    );
}

#[test]
fn reviewed_script_must_be_unchanged() {
    let reviewed = identity("demo.js", "h1");
    assert!(unchanged(&reviewed, &identity("demo.js", "h1")));
    assert!(
        !unchanged(&reviewed, &identity("demo.js", "h2")),
        "content replacement is detected"
    );
    assert!(!unchanged(&reviewed, &identity("moved.js", "h1")));
}
