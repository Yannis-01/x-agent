pub(crate) use agent_approval::RuntimeApprovalPlugin;
pub(crate) use agent_service_contracts::RuntimeApprovalService;
// 运行时审批的代次绑定与可信存储端口。

#[cfg(test)]
#[path = "../../tests/unit/approval/store/tests.rs"]
mod tests;
