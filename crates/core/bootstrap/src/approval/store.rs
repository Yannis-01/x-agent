pub(crate) use authorization_and_approval_contracts::services::RuntimeApprovalService;
pub(crate) use codeagent_plugin_authorization_and_approval::approval::RuntimeApprovalPlugin;
// 运行时审批的代次绑定与可信存储端口。

#[cfg(test)]
#[path = "../../tests/unit/approval/store/tests.rs"]
mod tests;
