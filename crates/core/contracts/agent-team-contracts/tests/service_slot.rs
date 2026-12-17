//! 服务槽的形状与名字。

use std::sync::Arc;

use agent_team_contracts::AgentTeamService;
use agent_team_contracts::team::AgentTeam;
use cordis_rs::Service;

/// 用字段形状钉住槽的构造面：字段类型或名字变了这里编译失败。
fn slot_shape(team: Arc<dyn AgentTeam>) -> AgentTeamService {
    AgentTeamService { team }
}

#[test]
fn service_name_is_stable() {
    assert_eq!(AgentTeamService::NAME, "codeagent.agent.team");
    // 引用一次构造面函数，钉住字段形状（未调用的私有函数只给编译器看）。
    let _ = slot_shape as fn(Arc<dyn AgentTeam>) -> AgentTeamService;
}
