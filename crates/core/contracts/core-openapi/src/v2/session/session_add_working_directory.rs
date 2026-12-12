use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionAddWorkingDirectoryBody;
use core_wire::requests::session::SessionAddWorkingDirectoryPath;
use core_wire::requests::session::SessionAddWorkingDirectoryQuery;
use core_wire::responses::session::SessionAddWorkingDirectoryResponse200;

/// `POST /session/{sessionID}/working-directory` — 添加额外工作目录。
pub const SESSION_ADD_WORKING_DIRECTORY: SdkContract =
    SdkContract::v2("session.addWorkingDirectory")
        .post("/session/{sessionID}/working-directory")
        .internal()
        .auth(Auth::scope("sessions:write"))
        .path_params::<SessionAddWorkingDirectoryPath>()
        .query::<SessionAddWorkingDirectoryQuery>()
        .body(Body::required_json::<SessionAddWorkingDirectoryBody>(
            "WorkingDirectoryAddRequest",
        ))
        .tags(&["session"])
        .capability("session", "update")
        .summary("添加额外工作目录")
        .returns(Response::json::<SessionAddWorkingDirectoryResponse200>(
            200,
            "WorkingDirectoryList",
            "更新后的工作目录列表",
        ));
