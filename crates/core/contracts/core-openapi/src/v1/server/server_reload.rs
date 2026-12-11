use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::server::ServerReloadBody;
use core_wire::requests::server::ServerReloadQuery;
use core_wire::responses::server::ServerReloadResponse200;

pub const SERVER_RELOAD: SdkContract = SdkContract::v1("server.reload")
    .post("/server/reload")
    .public()
    .auth(Auth::scope("server:write"))
    .query::<ServerReloadQuery>()
    .body(Body::required_json::<ServerReloadBody>("ReloadRequest"))
    .tags(&["server"])
    .summary("重新加载扩展")
    .description("重新加载扩展配置（skills/commands、MCP 服务器、插件）。支持按 scope（user/project/all）和类型过滤。全部成功返回 200，部分失败返回 207，全部失败返回 500，若正在重新加载中则返回 409。")
    .returns(Response::json::<ServerReloadResponse200>(200, "ReloadResult", "按类型的重新加载结果状态"));
