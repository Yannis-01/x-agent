use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::agent::AgentAddBody;
use core_wire::responses::agent::AgentAddResponse200;

/// `POST /agent/add` — 从 AI 应用市场安装 Agent。
pub const AGENT_ADD: SdkContract = SdkContract::v2("agent.add")
    .post("/agent/add")
    .internal()
    .auth(Auth::root())
    .body(Body::required_json::<AgentAddBody>("AgentAddRequest"))
    .tags(&["agent"])
    .summary("从 AI 应用市场安装 Agent")
    .returns(Response::json::<AgentAddResponse200>(
        200,
        "AgentAddResponse",
        "安装结果（成功或失败均返回 200）",
    ));
