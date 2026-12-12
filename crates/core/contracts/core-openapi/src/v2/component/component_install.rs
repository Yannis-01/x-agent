use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::component::ComponentInstallBody;
use core_wire::requests::component::ComponentInstallQuery;
use core_wire::responses::component::ComponentInstallResponse200;

/// `POST /components/install` — Batch install/upgrade/downgrade components.
pub const COMPONENT_INSTALL: SdkContract = SdkContract::v2("component.install")
    .post("/components/install")
    .internal()
    .auth(Auth::scope("market:write"))
    .query::<ComponentInstallQuery>()
    .body(Body::required_json::<ComponentInstallBody>(
        "ComponentInstallBody",
    ))
    .tags(&["component"])
    .summary("Batch install/upgrade/downgrade components")
    .description("根据声明的版本约束和目标版本，批量执行组件安装/升级/降级操作。支持 5 类组件。")
    .returns(Response::json::<ComponentInstallResponse200>(
        200,
        "ComponentInstallResponse",
        "安装结果（每个组件的成功/失败）",
    ));
