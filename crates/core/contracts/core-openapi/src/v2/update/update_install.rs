use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::update::UpdateInstallBody;
use core_wire::responses::update::UpdateInstallResponse200;

/// `POST /update/install` — 启动安装器（安装会替换当前进程，普通 JSON 响应）。
pub const UPDATE_INSTALL: SdkContract = SdkContract::v2("update.install")
    .post("/update/install")
    .internal()
    .auth(Auth::scope("update:write"))
    .body(Body::required_json::<UpdateInstallBody>(
        "UpdateInstallRequest",
    ))
    .tags(&["update"])
    .summary("启动安装器（安装会替换当前进程，普通 JSON 响应）")
    .returns(Response::json::<UpdateInstallResponse200>(
        200,
        "UpdateInstallResponse",
        "安装器启动结果（success/message/should_exit）",
    ));
