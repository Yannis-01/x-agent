use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionFilesPath;
use core_wire::responses::session::SessionFilesResponse200;

pub const SESSION_FILES: SdkContract = SdkContract::v2("session.files")
    .get("/session/{sessionID}/files")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionFilesPath>()
    .tags(&["session"])
    .capability("session", "get")
    .summary("获取会话已跟踪文件列表")
    .returns(Response::json::<SessionFilesResponse200>(
        200,
        "SessionFilesResponse",
        "会话已跟踪文件列表（路径 + 大小 + 读取时间）",
    ));
