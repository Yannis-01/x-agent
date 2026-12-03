//! 检查权限扩展的业务标识，拒绝空标识和重复标识。
use crate::contracts::permission::PermissionError;
use std::collections::BTreeSet;

pub(super) fn permission_extension_error(id: &str) -> PermissionError {
    PermissionError::PolicyUnavailable(id.to_owned())
}
pub(super) fn check_permission_extension_id(
    ids: &mut BTreeSet<String>,
    id: &str,
) -> Result<(), PermissionError> {
    if id.trim().is_empty() || !ids.insert(id.to_owned()) {
        return Err(PermissionError::InvalidRequest(
            "empty or ambiguous extension identifier".into(),
        ));
    }
    Ok(())
}
