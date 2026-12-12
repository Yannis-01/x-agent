use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::component::ComponentDisableBody;
use core_wire::requests::component::ComponentDisableQuery;
use core_wire::responses::component::ComponentDisableResponse200;

/// `POST /components/disable` — Disable a component.
pub const COMPONENT_DISABLE: SdkContract = SdkContract::v2("component.disable")
    .post("/components/disable")
    .internal()
    .auth(Auth::scope("market:write"))
    .query::<ComponentDisableQuery>()
    .body(Body::required_json::<ComponentDisableBody>(
        "ComponentDisableBody",
    ))
    .tags(&["component"])
    .summary("Disable a component")
    .description("禁用指定组件（写入 disabled 标记）。")
    .returns(Response::json::<ComponentDisableResponse200>(
        200,
        "ComponentDisableResponse",
        "操作结果",
    ));
