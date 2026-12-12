use crate::{Auth, Response, SdkContract};
use core_wire::requests::component::ComponentListQuery;
use core_wire::responses::component::ComponentListResponse200;

/// `GET /components` — List all component declarations with installation status.
pub const COMPONENT_LIST: SdkContract = SdkContract::v2("component.list")
    .get("/components")
    .internal()
    .auth(Auth::scope("discovery:read"))
    .query::<ComponentListQuery>()
    .tags(&["component"])
    .summary("List all component declarations with installation status")
    .description("加载 market-deps + inner-deps 声明，对比已安装版本和市场最新版本，返回 5 类组件（skill/command/mcp/agent/plugin）的状态列表。")
    .returns(Response::json::<ComponentListResponse200>(200, "ComponentListResponse", "组件状态列表"));
