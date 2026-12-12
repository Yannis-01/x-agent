use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionRemoveDirectoryBody;
use core_wire::requests::session::SessionRemoveDirectoryPath;
use core_wire::requests::session::SessionRemoveDirectoryQuery;
use core_wire::responses::session::SessionRemoveDirectoryResponse200;

/// `DELETE /session/{sessionID}/working-directory` — 删除额外工作目录。
pub const SESSION_REMOVE_DIRECTORY: SdkContract = SdkContract::v2("session.remove_directory")
    .delete("/session/{sessionID}/working-directory")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionRemoveDirectoryPath>()
    .query::<SessionRemoveDirectoryQuery>()
    .body(Body::required_json::<SessionRemoveDirectoryBody>(
        "WorkingDirectoryRemoveRequest",
    ))
    .tags(&["session"])
    .capability("session", "update")
    .summary("删除额外工作目录")
    .returns(Response::json::<SessionRemoveDirectoryResponse200>(
        200,
        "WorkingDirectoryList",
        "删除后的剩余工作目录列表",
    ));
