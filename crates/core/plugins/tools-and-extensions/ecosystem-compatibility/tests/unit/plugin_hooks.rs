//! 工具决策合并的优先级。

use super::*;

#[test]
fn ut_strict_decision_prefers_deny_then_ask() {
    let allow = strict_decision(PreToolDecision::Allow, DecisionKind::Allow, None);
    assert_eq!(allow, PreToolDecision::Allow);
    let ask = strict_decision(allow, DecisionKind::Ask, Some("review".to_owned()));
    assert_eq!(
        ask,
        PreToolDecision::Ask {
            reason: "review".to_owned()
        }
    );
    let deny = strict_decision(ask, DecisionKind::Deny, Some("blocked".to_owned()));
    assert_eq!(
        deny,
        PreToolDecision::Deny {
            reason: "blocked".to_owned(),
            code: None,
        }
    );
}

#[test]
fn ut_compacting_instructions_follow_legacy_join_semantics() {
    assert_eq!(
        compacting_instruction_text(Some("focus"), &["a", "b"]).as_deref(),
        Some("focus\n\na\nb")
    );
    assert_eq!(
        compacting_instruction_text(None, &["a", "b"]).as_deref(),
        Some("a\nb")
    );
    assert_eq!(
        compacting_instruction_text(Some("focus"), &[]).as_deref(),
        Some("focus")
    );
    assert_eq!(compacting_instruction_text(None, &[]), None);
}

#[test]
fn ut_shell_env_view_round_trips_strings_and_removals() {
    let mut env = BTreeMap::new();
    env.insert(OsString::from("PATH"), Some(OsString::from("C:/bin")));
    env.insert(OsString::from("EMPTY"), None);

    let view = shell_env_view(&env);
    let restored = view.as_object().map(shell_env_from_view).unwrap();

    assert_eq!(restored, env);
}

#[test]
fn ut_only_ok_outcomes_contribute_patches_and_decisions() {
    // `cancelled` 不在 OutcomeKind 里，按契约回退成 infrastructure；它带的决定与 patch 都不生效。
    let outcomes: Vec<PluginOutcome> = serde_json::from_value(serde_json::json!([
        {
            "pluginId": "p1",
            "outcome": "cancelled",
            "decision": {"kind": "deny", "reason": "from a failed run"},
            "patch": [{"op": "replace", "path": "/output", "value": "changed"}]
        },
        {"pluginId": "p2", "outcome": "not_run", "decision": {"kind": "ask"}}
    ]))
    .unwrap();
    assert_eq!(outcomes[0].outcome, OutcomeKind::Infrastructure);
    assert_eq!(merge_outcomes(&outcomes), PreToolDecision::Allow);
    let mut view = serde_json::json!({"output": "before", "title": null, "metadata": null});
    apply_plugin_patches(&mut view, "tools/call", HookPhase::After, &outcomes).unwrap();
    assert_eq!(view["output"], "before");
}

#[test]
fn ut_permission_listener_failures_deny() {
    // 已知的 infrastructure 与不认识的 outcome（回退成 infrastructure）都拒绝；其他链上同样的结果不改变决定。
    for outcome in ["infrastructure", "cancelled"] {
        let outcomes: Vec<PluginOutcome> = serde_json::from_value(serde_json::json!([
            {"pluginId": "guard", "outcome": outcome},
            {"pluginId": "other", "outcome": "ok", "decision": {"kind": "allow"}}
        ]))
        .unwrap();
        assert!(
            matches!(permission_decision(&outcomes), PreToolDecision::Deny { .. }),
            "{outcome}"
        );
        assert_eq!(
            merge_outcomes(&outcomes),
            PreToolDecision::Allow,
            "{outcome}"
        );
    }
    let not_run: Vec<PluginOutcome> = serde_json::from_value(serde_json::json!([
        {"pluginId": "idle", "outcome": "not_run"}
    ]))
    .unwrap();
    assert_eq!(permission_decision(&not_run), PreToolDecision::Allow);
}

#[tokio::test]
async fn ut_tool_hooks_are_skipped_when_the_unit_cannot_start() {
    use codeagent_compatibility_plugin_host_manager::{SidecarPolicy, UnitProcessTransport};
    // Node 不存在：单元拉起失败，清单里也就没有任何 hook。工具链不派发、不再试拉起，内建工具照常执行。
    let node = "/nonexistent/node-for-codeagent-extension-test";
    let mut policy = SidecarPolicy::new(node, "runtime.js", "workspace");
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(
        policy,
        Arc::new(UnitProcessTransport::new(node, "runtime.js")),
    );
    assert!(bridge.ensure_ready().await.is_err());
    let dispatch = dispatch_tool_hook(
        &bridge,
        "tools/call",
        HookPhase::Before,
        json!({"tool": "read"}),
        "s-1",
        Some("main"),
        1_000,
        "c-1",
    )
    .await;
    assert!(matches!(dispatch, ToolHookDispatch::NoListener));
    assert!(!bridge.listens(PERMISSION_EVENT, HookPhase::Decide));
}
