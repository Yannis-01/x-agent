//! agent_team 插件的 Cordis Service 槽。
//!
//! 槽只持有领域端口，不解释端口行为：档案、邮箱、身份、生命周期、关闭、审批与
//! 回收都留在插件内部。消费方按 [`cordis_rs::Service::NAME`] 取服务引用，
//! 再从字段上调用端口方法。

use std::sync::Arc;

use crate::team::AgentTeam;

/// 团队层对外发布的服务。
pub struct AgentTeamService {
    /// 团队端口。
    pub team: Arc<dyn AgentTeam>,
}

impl cordis_rs::Service for AgentTeamService {
    const NAME: &'static str = "codeagent.agent.team";
}
