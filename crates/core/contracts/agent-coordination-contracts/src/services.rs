//! agent_coordination 插件的 Cordis Service 槽。
//!
//! 槽只持有领域端口，不解释端口行为：定义解析、路由、门控、执行、结果汇总、恢复与
//! 团队持久化都留在插件内部。消费方按 [`cordis_rs::Service::NAME`] 取服务引用，
//! 再从字段上调用端口方法。

use std::sync::Arc;

use crate::subagent::Subagent;
use crate::team::AgentTeam;

/// 协同层对外发布的服务。
pub struct AgentCoordinationService {
    /// 子代理端口。
    pub subagent: Arc<dyn Subagent>,
    /// 团队端口。
    pub team: Arc<dyn AgentTeam>,
}

impl cordis_rs::Service for AgentCoordinationService {
    const NAME: &'static str = "codeagent.agent.coordination";
}
