//! Core-side service/call routing and SDK grant validation.

use crate::protocol::{SDK_METHODS, ServiceCall, ServiceErrorBody, ServiceResult};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeSet;

#[async_trait]
pub trait SidecarServiceRouter: Send + Sync + 'static {
    async fn call(&self, call: ServiceCall) -> Result<Value, ServiceErrorBody>;
}

pub fn validate_grant(
    call: &ServiceCall,
    grants: &[crate::protocol::HookGrant],
) -> Result<(), ServiceErrorBody> {
    let mut methods = BTreeSet::new();
    methods.extend(SDK_METHODS);
    if call.service != "sdk" {
        return Err(ServiceErrorBody {
            code: "service.not_offered".to_owned(),
            message: "only sdk service calls are offered".to_owned(),
            detail: None,
        });
    }
    if !methods.contains(call.method.as_str()) {
        return Err(ServiceErrorBody {
            code: "sdk.method_not_whitelisted".to_owned(),
            message: format!("sdk.{} is not whitelisted", call.method),
            detail: None,
        });
    }
    if call.service_seq.trim().is_empty() {
        return Err(ServiceErrorBody {
            code: "invalid_request".to_owned(),
            message: "serviceSeq is empty".to_owned(),
            detail: None,
        });
    }
    let capable_grants = grants.iter().filter(|grant| {
        grant.kind == crate::protocol::GrantKind::Sdk
            && grant
                .capabilities
                .iter()
                .any(|capability| capability == &call.method)
    });
    let capable_grants: Vec<_> = capable_grants.collect();
    if capable_grants.is_empty() {
        return Err(ServiceErrorBody {
            code: "grant.missing".to_owned(),
            message: format!(
                "sdk.{} is not granted for plugin {}",
                call.method, call.plugin_id
            ),
            detail: None,
        });
    }
    if !capable_grants.iter().any(|grant| {
        grant
            .session_ids
            .iter()
            .any(|session_id| session_id == "*" || session_id == &call.ctx.session_id)
    }) {
        return Err(ServiceErrorBody {
            code: "session.out_of_scope".to_owned(),
            message: format!(
                "session {} is not authorized for plugin {}",
                call.ctx.session_id, call.plugin_id
            ),
            detail: None,
        });
    }
    if call.call_id.trim().is_empty() {
        return Err(ServiceErrorBody {
            code: "invalid_request".to_owned(),
            message: "callId is empty".to_owned(),
            detail: None,
        });
    }
    Ok(())
}

pub fn service_ok(result: &ServiceResult) -> bool {
    result.ok
}

#[cfg(test)]
#[path = "../tests/unit/service.rs"]
mod tests;
