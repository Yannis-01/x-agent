use super::*;
use crate::protocol::{GrantKind, HookContext, HookGrant};

fn call(method: &str, session: &str) -> ServiceCall {
    ServiceCall {
        plugin_id: "demo".to_owned(),
        service: "sdk".to_owned(),
        method: method.to_owned(),
        args: serde_json::json!({"sessionID": session, "prompt": "hello"}),
        ctx: HookContext {
            session_id: session.to_owned(),
            agent_id: Some("main".to_owned()),
            cwd: None,
            invoke: None,
            frame: None,
        },
        service_seq: 1,
        call_id: "hook-1".to_owned(),
    }
}

fn grant(session: &str) -> HookGrant {
    HookGrant {
        grant_id: "g-1".to_owned(),
        kind: GrantKind::Sdk,
        session_ids: vec![session.to_owned()],
        capabilities: vec!["promptAsync".to_owned()],
    }
}

#[test]
fn ut_prompt_async_authorized_grant_passes() {
    let request = call("promptAsync", "s-1");
    assert!(validate_grant(&request, &[grant("s-1")]).is_ok());
}

#[test]
fn ut_out_of_scope_session_is_rejected() {
    let request = call("promptAsync", "s-2");
    let error = validate_grant(&request, &[grant("s-1")]).unwrap_err();
    assert_eq!(error.code, "session.out_of_scope");
}

#[test]
fn ut_missing_capability_is_grant_missing() {
    let request = call("session.fork", "s-1");
    let error = validate_grant(&request, &[grant("s-1")]).unwrap_err();
    assert_eq!(error.code, "grant.missing");
}

#[test]
fn ut_method_outside_whitelist_is_rejected() {
    let request = call("deleteSession", "s-1");
    let error = validate_grant(&request, &[grant("s-1")]).unwrap_err();
    assert_eq!(
        error.code,
        external_wire::boundary::REASON_SERVICE_NOT_OFFERED
    );
}
