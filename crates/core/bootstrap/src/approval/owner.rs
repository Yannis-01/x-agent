//! 提交关联审批决定时使用的宿主身份检查。

use super::{ApprovalError, RequestIdentity, TokenScope, require_launcher, require_operator};
use crate::ServerState;
use axum::http::HeaderMap;
use codeagent_plugin_authorization_and_approval::plugin::approval::decision::DecisionOwner;

pub(crate) const RESPOND_PATH: &str = "/api/v1/approvals/{approval_id}/respond";

pub(super) fn decision_owner(
    state: &ServerState,
    headers: &HeaderMap,
    approval_id: &str,
    actual_listener: bool,
) -> Result<Option<DecisionOwner>, ApprovalError> {
    if !super::is_runtime_approval_id(approval_id) {
        require_launcher(state, headers)?;
        return Ok(None);
    }
    if actual_listener
        && let Some(RequestIdentity::Device {
            owner_id,
            device_id,
        }) = state.identify(headers, TokenScope::Write)
    {
        // 只有经过真实本机监听入口的设备才能依赖其 Host、Origin 和 CSRF 校验。
        return Ok(Some(DecisionOwner {
            subject: owner_id,
            device: device_id,
        }));
    }
    require_operator(state, headers).map(|()| None)
}
