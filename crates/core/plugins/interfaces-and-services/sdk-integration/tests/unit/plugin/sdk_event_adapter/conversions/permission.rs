//! 权限事件转换：新格式转换为 SDK 字段，历史格式交回调用方原样输出，结果能按 SDK 类型解码。
use super::*;
use crate::plugin::sdk_event_adapter::adapt_public_event;
use core_contracts::sse_event::EnvelopeVisibility;
use core_wire::events::permission::{
    EventPermissionAskedProperties, EventPermissionModeChangedProperties,
    EventPermissionRepliedProperties, EventPermissionRepliedPropertiesReply,
    EventPermissionRulesUpdatedProperties, EventPermissionTimeoutProperties,
};
use serde_json::json;

fn event(kind: &str, properties: Value) -> PublicEventEnvelope {
    PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        kind,
        "2026-12-08T02:08:00.407Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s")
}

fn adapted(kind: &str, properties: Value) -> Value {
    let converted = match kind {
        "permission.asked" => asked(&event(kind, properties)),
        "permission.replied" => replied(&event(kind, properties)),
        "permission.timeout" => timeout(&event(kind, properties)),
        "permission.mode_changed" => mode_changed(&event(kind, properties)),
        "permission.rules_updated" => rules_updated(&event(kind, properties)),
        _ => unreachable!(),
    }
    .unwrap()
    .expect("new-format properties are converted");
    let (kind_out, properties) = converted.into_parts();
    assert_eq!(kind_out, kind);
    properties
}

/// SDV for the asked event.
/// # Brief
/// The internal snake_case properties become the SDK fields and decode as the SDK type.
#[test]
fn sdv_asked_converts_to_sdk_fields() {
    let properties = adapted(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": { "command": "git status" },
            "patterns": [],
            "always": [],
            "call_id": "call-1",
            "message_id": "msg-1"
        }),
    );
    assert_eq!(
        properties,
        json!({
            "id": "perm-1",
            "permission": "Bash",
            "patterns": [],
            "always": [],
            "metadata": { "command": "git status" },
            "tool": { "messageID": "msg-1", "callID": "call-1" },
            "sessionID": "s"
        })
    );
    let sdk: EventPermissionAskedProperties = serde_json::from_value(properties).unwrap();
    assert_eq!(sdk.id, "perm-1");
    assert_eq!(sdk.permission, "Bash");
}

/// SDV for the tool locator of the asked event.
/// # Brief
/// The tool locator is emitted only when both the message id and the call id are present.
#[test]
fn sdv_asked_omits_tool_without_both_ids() {
    let base = json!({
        "request_id": "perm-1",
        "tool": "Bash",
        "input": {},
        "patterns": [],
        "always": []
    });
    let mut call_only = base.clone();
    call_only["call_id"] = json!("call-1");
    assert!(!adapted("permission.asked", call_only).get("tool").is_some());
    let mut message_only = base.clone();
    message_only["message_id"] = json!("msg-1");
    assert!(
        !adapted("permission.asked", message_only)
            .get("tool")
            .is_some()
    );
    let mut both = base;
    both["call_id"] = json!("call-1");
    both["message_id"] = json!("msg-1");
    assert_eq!(
        adapted("permission.asked", both)["tool"],
        json!({ "messageID": "msg-1", "callID": "call-1" })
    );
}

/// SDV for the danger mark of the asked event.
/// # Brief
/// The internal `is_danger` mark reaches the SDK event under the same name and decodes as the SDK
/// type; it stays absent when the internal event has none.
#[test]
fn sdv_asked_carries_is_danger() {
    let properties = adapted(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": { "command": "python -c 'print(1)'" },
            "patterns": [],
            "always": [],
            "is_danger": true
        }),
    );
    assert_eq!(properties["is_danger"], json!(true));
    let sdk: EventPermissionAskedProperties = serde_json::from_value(properties).unwrap();
    assert_eq!(sdk.is_danger, Some(true));

    let properties = adapted(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Read",
            "input": { "file_path": "a.txt" },
            "patterns": [],
            "always": []
        }),
    );
    assert!(properties.get("is_danger").is_none(), "{properties}");
}

/// SDV for a malformed danger mark.
/// # Brief
/// `is_danger` that is not a boolean fails conversion instead of being dropped silently.
#[test]
fn sdv_asked_rejects_non_boolean_is_danger() {
    let result = asked(&event(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": {},
            "patterns": [],
            "always": [],
            "is_danger": "yes"
        }),
    ));
    assert!(matches!(result, Err(SseOutputError::ConversionFailed)));
}

/// SDV for the extras of the asked event.
/// # Brief
/// The internal `extras` object is carried into the SDK event unchanged and decodes as the SDK type.
#[test]
fn sdv_asked_carries_extras_unchanged() {
    let properties = adapted(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": { "command": "git status" },
            "patterns": [],
            "always": [],
            "extras": { "subagent": { "team": "blue" }, "attempt": 2 }
        }),
    );
    assert_eq!(
        properties["extras"],
        json!({ "subagent": { "team": "blue" }, "attempt": 2 })
    );
    let sdk: EventPermissionAskedProperties = serde_json::from_value(properties).unwrap();
    assert_eq!(sdk.extras.as_ref().and_then(|e| e.get("attempt")), Some(&json!(2)));
}

/// SDV for the absence of extras.
/// # Brief
/// An internal event without `extras` produces an SDK event without the field.
#[test]
fn sdv_asked_omits_extras_when_absent() {
    let properties = adapted(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": {},
            "patterns": [],
            "always": []
        }),
    );
    assert!(properties.get("extras").is_none(), "{properties}");
}

/// SDV for a malformed extras object.
/// # Brief
/// `extras` that is not an object fails conversion instead of being dropped silently.
#[test]
fn sdv_asked_rejects_non_object_extras() {
    let result = asked(&event(
        "permission.asked",
        json!({
            "request_id": "perm-1",
            "tool": "Bash",
            "input": {},
            "patterns": [],
            "always": [],
            "extras": "not-an-object"
        }),
    ));
    assert!(matches!(result, Err(SseOutputError::ConversionFailed)));
}

/// SDV for the resolved event.
/// # Brief
/// Once replies carry an effective reply of once, always replies wait for the effect, and rejects,
/// expiries and cancellations are reported as reject.
#[test]
fn sdv_resolved_converts_reply_and_effective_reply() {
    assert_eq!(
        adapted(
            "permission.replied",
            json!({ "request_id": "perm-1", "outcome": "approved", "reply": "once", "revision": 3 })
        ),
        json!({ "sessionID": "s", "requestID": "perm-1", "reply": "once", "effective_reply": "once" })
    );
    assert_eq!(
        adapted(
            "permission.replied",
            json!({ "request_id": "perm-1", "outcome": "approved", "reply": "always", "revision": 3 })
        ),
        json!({ "sessionID": "s", "requestID": "perm-1", "reply": "always" })
    );
    for outcome in ["rejected", "expired", "cancelled"] {
        let mut source = json!({ "request_id": "perm-1", "outcome": outcome, "revision": 3 });
        if outcome == "rejected" {
            source["reply"] = json!("reject");
        }
        assert_eq!(
            adapted("permission.replied", source),
            json!({ "sessionID": "s", "requestID": "perm-1", "reply": "reject", "effective_reply": "reject" }),
            "{outcome}"
        );
    }
    let sdk: EventPermissionRepliedProperties = serde_json::from_value(adapted(
        "permission.replied",
        json!({ "request_id": "perm-1", "outcome": "approved", "reply": "once", "revision": 3 }),
    ))
    .unwrap();
    assert_eq!(sdk.reply, EventPermissionRepliedPropertiesReply::Once);
}

/// SDV for the effect-resolved event.
/// # Brief
/// The reply is always; the effective reply is always when applied, once when not applied, and
/// absent when the outcome is unknown.
#[test]
fn sdv_effect_resolved_converts_effective_reply() {
    for (outcome, effective) in [
        ("applied", Some("always")),
        ("not_applied", Some("once")),
        ("outcome_unknown", None),
    ] {
        let mut source = json!({ "request_id": "perm-1", "outcome": outcome, "revision": 4 });
        let mut wire = json!({ "sessionID": "s", "requestID": "perm-1", "reply": "always" });
        if let Some(effective) = effective {
            source["effective_reply"] = json!(effective);
            wire["effective_reply"] = json!(effective);
        }
        assert_eq!(adapted("permission.replied", source), wire, "{outcome}");
    }
}

/// SDV for the timeout, mode and rules events.
/// # Brief
/// Each converts to the SDK fields and decodes as its SDK type; the timeout carries only the two
/// fields its SDK type declares.
#[test]
fn sdv_timeout_mode_and_rules_convert_to_sdk_fields() {
    let timeout = adapted(
        "permission.timeout",
        json!({ "request_id": "perm-1", "reason": "wait timed out" }),
    );
    assert_eq!(
        timeout,
        json!({ "requestId": "perm-1", "reason": "wait timed out" })
    );
    let sdk: EventPermissionTimeoutProperties = serde_json::from_value(timeout).unwrap();
    assert_eq!(sdk.request_id, "perm-1");

    let mode = adapted(
        "permission.mode_changed",
        json!({ "mode": "plan", "revision": 2 }),
    );
    assert_eq!(
        mode,
        json!({ "sessionID": "s", "mode": "plan", "available": true })
    );
    let sdk: EventPermissionModeChangedProperties = serde_json::from_value(mode).unwrap();
    assert_eq!(sdk.mode, "plan");
    assert_eq!(sdk.available, Some(true));

    let rules = adapted(
        "permission.rules_updated",
        json!({
            "allow_rules": { "localSettings": ["Bash(git status)"] },
            "deny_rules": {},
            "ask_rules": { "session": ["Bash(git push)"] },
            "revision": 5
        }),
    );
    assert_eq!(
        rules,
        json!({
            "sessionID": "s",
            "allowRules": { "localSettings": ["Bash(git status)"] },
            "denyRules": {},
            "askRules": { "session": ["Bash(git push)"] }
        })
    );
    let sdk: EventPermissionRulesUpdatedProperties = serde_json::from_value(rules).unwrap();
    assert_eq!(
        sdk.allow_rules["localSettings"],
        json!(["Bash(git status)"])
    );
}

/// SDV for records written before the change.
/// # Brief
/// Payloads without the new-format marker keys are handed back for every event except the
/// timeout, whose adapter reads the historical request id keys directly.
#[test]
fn sdv_legacy_payloads_are_left_untouched() {
    for (kind, legacy) in [
        (
            "permission.asked",
            json!({ "id": "perm-1", "sessionID": "s", "permission": "Bash", "patterns": [],
                    "metadata": {}, "always": [] }),
        ),
        (
            "permission.replied",
            json!({ "sessionID": "s", "requestID": "perm-1", "reply": "once",
                    "effectiveReply": "once" }),
        ),
        (
            "permission.mode_changed",
            json!({ "sessionID": "s", "mode": "plan", "available": true }),
        ),
        (
            "permission.rules_updated",
            json!({ "allowRules": {}, "denyRules": {}, "askRules": {} }),
        ),
    ] {
        let untouched = match kind {
            "permission.asked" => asked(&event(kind, legacy)),
            "permission.replied" => replied(&event(kind, legacy)),
            "permission.mode_changed" => mode_changed(&event(kind, legacy)),
            "permission.rules_updated" => rules_updated(&event(kind, legacy)),
            _ => unreachable!(),
        }
        .unwrap();
        assert!(untouched.is_none(), "{kind}");
    }
    assert_eq!(
        adapted(
            "permission.timeout",
            json!({ "requestID": "perm-1", "reason": "timed out" })
        ),
        json!({ "requestId": "perm-1", "reason": "timed out" })
    );
}

/// SDV for invalid and session-less payloads.
/// # Brief
/// New-format payloads with missing or mistyped fields fail, and events that the SDK types bind to
/// a session fail without a session.
#[test]
fn sdv_invalid_new_format_fails() {
    let sessionless = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "permission.asked",
        "2026-12-08T02:08:00.407Z",
        json!({ "request_id": "perm-1", "tool": "Bash", "input": {}, "patterns": [], "always": [] }),
    )
    .with_visibility(EnvelopeVisibility::Public);
    assert!(matches!(
        asked(&sessionless),
        Err(SseOutputError::InvalidEnvelope)
    ));
    for (kind, source) in [
        ("permission.asked", json!({ "request_id": "perm-1" })),
        (
            "permission.asked",
            json!({ "request_id": "perm-1", "tool": "Bash", "input": [], "patterns": [],
                    "always": [] }),
        ),
        ("permission.timeout", json!({ "request_id": "perm-1" })),
        (
            "permission.replied",
            json!({ "request_id": 7, "outcome": "approved" }),
        ),
        ("permission.mode_changed", json!({ "revision": 2 })),
        (
            "permission.rules_updated",
            json!({ "revision": 5, "allow_rules": [] }),
        ),
    ] {
        let failed = match kind {
            "permission.asked" => {
                asked(&event(kind, source.clone())).map(|converted| converted.is_some())
            }
            "permission.timeout" => {
                timeout(&event(kind, source.clone())).map(|converted| converted.is_some())
            }
            "permission.replied" => {
                replied(&event(kind, source.clone())).map(|converted| converted.is_some())
            }
            "permission.mode_changed" => {
                mode_changed(&event(kind, source.clone())).map(|converted| converted.is_some())
            }
            "permission.rules_updated" => {
                rules_updated(&event(kind, source.clone())).map(|converted| converted.is_some())
            }
            _ => unreachable!(),
        };
        assert!(failed.is_err(), "{kind}: {source}");
    }
}

/// SDV for the table keys of the approval envelope-path permission events.
/// # Brief
/// The four approval events land in the ledger under their process event names; the table maps
/// each domain name and its legacy wire name to the same adapter, so both generations produce the
/// byte-identical SDK event.
#[test]
fn sdv_approval_domain_name_keys_translate_envelope_records() {
    let asked_source = json!({
        "request_id": "perm-1",
        "tool": "Bash",
        "input": { "command": "git status" },
        "patterns": ["Bash(git status)"],
        "always": ["Bash(git push)"],
        "call_id": "call-1",
        "message_id": "msg-1"
    });
    let asked_wire = json!({
        "id": "perm-1",
        "permission": "Bash",
        "patterns": ["Bash(git status)"],
        "always": ["Bash(git push)"],
        "metadata": { "command": "git status" },
        "tool": { "messageID": "msg-1", "callID": "call-1" },
        "sessionID": "s"
    });
    let domain_asked = adapt_public_event(&event(
        "permission-approval/request.asked",
        asked_source.clone(),
    ))
    .expect("a domain-name asked record adapts");
    let legacy_asked = adapt_public_event(&event("permission.asked", asked_source))
        .expect("a legacy asked record adapts");
    assert_eq!(domain_asked, ("permission.asked".to_owned(), asked_wire));
    assert_eq!(domain_asked, legacy_asked);

    let timeout_source = json!({ "request_id": "perm-1", "reason": "wait timed out" });
    let timeout_wire = json!({ "requestId": "perm-1", "reason": "wait timed out" });
    let domain_timeout = adapt_public_event(&event(
        "permission-approval/request.timed_out",
        timeout_source.clone(),
    ))
    .expect("a domain-name timeout record adapts");
    let legacy_timeout = adapt_public_event(&event("permission.timeout", timeout_source))
        .expect("a legacy timeout record adapts");
    assert_eq!(domain_timeout, ("permission.timeout".to_owned(), timeout_wire));
    assert_eq!(domain_timeout, legacy_timeout);

    let resolved_source =
        json!({ "request_id": "perm-1", "outcome": "approved", "reply": "once", "revision": 3 });
    let resolved_wire = json!({
        "sessionID": "s",
        "requestID": "perm-1",
        "reply": "once",
        "effective_reply": "once"
    });
    let domain_resolved = adapt_public_event(&event(
        "permission-approval/request.resolved",
        resolved_source.clone(),
    ))
    .expect("a domain-name resolved record adapts");
    let legacy_resolved = adapt_public_event(&event("permission.replied", resolved_source))
        .expect("a legacy resolved record adapts");
    assert_eq!(domain_resolved, ("permission.replied".to_owned(), resolved_wire));
    assert_eq!(domain_resolved, legacy_resolved);

    let effect_source = json!({
        "request_id": "perm-1",
        "outcome": "applied",
        "effective_reply": "always",
        "revision": 4
    });
    let effect_wire = json!({
        "sessionID": "s",
        "requestID": "perm-1",
        "reply": "always",
        "effective_reply": "always"
    });
    let domain_effect = adapt_public_event(&event(
        "permission-approval/request.effect_resolved",
        effect_source.clone(),
    ))
    .expect("a domain-name effect record adapts");
    let legacy_effect = adapt_public_event(&event("permission.replied", effect_source))
        .expect("a legacy effect record adapts");
    assert_eq!(domain_effect, ("permission.replied".to_owned(), effect_wire));
    assert_eq!(domain_effect, legacy_effect);
}

/// SDV for the table keys of the envelope-path permission events.
/// # Brief
/// Records written through the envelope path carry the process event names; the table maps both
/// generations to the same adapters, so a domain-name record and a legacy wire-name record
/// produce the same SDK event.
#[test]
fn sdv_domain_name_keys_translate_envelope_records() {
    let mode_properties = json!({ "mode": "plan", "revision": 2 });
    let mode_wire = json!({ "sessionID": "s", "mode": "plan", "available": true });
    let domain_mode = adapt_public_event(&event(
        "permission/session.mode_changed",
        mode_properties.clone(),
    ))
    .expect("a domain-name mode record adapts");
    let legacy_mode = adapt_public_event(&event("permission.mode_changed", mode_properties))
        .expect("a legacy mode record adapts");
    assert_eq!(domain_mode, ("permission.mode_changed".to_owned(), mode_wire));
    assert_eq!(domain_mode, legacy_mode);

    let rules_source = json!({
        "allow_rules": { "localSettings": ["Bash(git status)"] },
        "deny_rules": {},
        "ask_rules": { "session": ["Bash(git push)"] },
        "revision": 5
    });
    let rules_wire = json!({
        "sessionID": "s",
        "allowRules": { "localSettings": ["Bash(git status)"] },
        "denyRules": {},
        "askRules": { "session": ["Bash(git push)"] }
    });
    let domain_rules =
        adapt_public_event(&event("permission/rules.updated", rules_source.clone()))
            .expect("a domain-name rules record adapts");
    let legacy_rules = adapt_public_event(&event("permission.rules_updated", rules_source))
        .expect("a legacy rules record adapts");
    assert_eq!(
        domain_rules,
        ("permission.rules_updated".to_owned(), rules_wire)
    );
    assert_eq!(domain_rules, legacy_rules);
}
