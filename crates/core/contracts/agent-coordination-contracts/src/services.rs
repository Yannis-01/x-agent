//! agent_coordination 插件的 Cordis Service 槽。
//!
//! 槽只持有领域端口，不解释端口行为：定义解析、路由、门控、执行、结果汇总、恢复与
//! 团队持久化都留在插件内部。消费方按 [`cordis_rs::Service::NAME`] 取服务引用，
//! 再从字段上调用端口方法。

use std::sync::Arc;

use crate::subagent::{Subagent, SubagentMetadataStore};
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

/// 子代理元数据存储的独立服务槽。
///
/// 只读消费方（例如 `session.children` 端点）不需要子代理派发与团队能力，只要求按标识读一份
/// `agent-<id>.meta.json`。把存储层单独发布成服务槽，消费方就不用为了读元数据去依赖整个
/// [`AgentCoordinationService`]，插件缺席时也只是这个能力不可用。
pub struct SubagentMetadataService {
    /// 元数据存储端口：按 [`crate::subagent::SubagentMetadataLocation`] 读写一份元数据。
    pub metadata_store: Arc<dyn SubagentMetadataStore>,
}

impl cordis_rs::Service for SubagentMetadataService {
    const NAME: &'static str = "codeagent.agent.subagent-metadata";
}
