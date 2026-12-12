use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::component::ComponentEnableBody;
use core_wire::requests::component::ComponentEnableQuery;
use core_wire::responses::component::ComponentEnableResponse200;

/// `POST /components/enable` — Enable a component.
pub const COMPONENT_ENABLE: SdkContract = SdkContract::v2("component.enable")
    .post("/components/enable")
    .internal()
    .auth(Auth::scope("market:write"))
    .query::<ComponentEnableQuery>()
    .body(Body::required_json::<ComponentEnableBody>(
        "ComponentEnableBody",
    ))
    .tags(&["component"])
    .summary("Enable a component")
    .description("启用指定组件（移除 disabled 标记）。")
    .returns(Response::json::<ComponentEnableResponse200>(
        200,
        "ComponentEnableResponse",
        "操作结果",
    ));
