use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionAddWorkingDirectoryPath;
use core_wire::requests::session::SessionAddWorkingDirectoryQuery;
use core_wire::responses::session::WorkingDirectoryList;

/// `GET /session/{sessionID}/working-directory` — 获取工作目录列表。
pub const SESSION_GET_WORKING_DIRECTORIES: SdkContract =
    SdkContract::v2("session.getWorkingDirectories")
        .get("/session/{sessionID}/working-directory")
        .public()
        .auth(Auth::scope("sessions:read"))
        .path_params::<SessionAddWorkingDirectoryPath>()
        .query::<SessionAddWorkingDirectoryQuery>()
        .tags(&["session"])
        .capability("session", "read")
        .summary("获取工作目录列表")
        .returns(Response::json::<WorkingDirectoryList>(
            200,
            "WorkingDirectoryList",
            "当前工作目录列表",
        ));
