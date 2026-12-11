use crate::{Auth, Response, SdkContract};
use core_wire::requests::component::ComponentCheckQuery;
use core_wire::responses::component::ComponentCheckResponse200;

/// `GET /components/check` — Check and install built-in extension component updates.
pub const COMPONENT_CHECK: SdkContract = SdkContract::v2("component.check")
    .get("/components/check")
    .internal()
    .auth(Auth::scope("discovery:read"))
    .query::<ComponentCheckQuery>()
    .tags(&["component"])
    .summary("Check and install built-in extension component updates")
    .description("执行组件自动检查流水线，返回安装结果供 TUI 生成 5 类通知（inner-deps 结果、market-deps 提示、auto-install 结果、合并失败、降级通知）")
    .returns(Response::json::<ComponentCheckResponse200>(200, "ComponentCheckResponse", "组件检查结果，包含全部安装成功/失败/手动/自动/内置扩展结果"));
