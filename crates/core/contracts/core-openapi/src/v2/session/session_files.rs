use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionFilesPath;
use core_wire::responses::session::SessionFilesResponse200;

pub const SESSION_FILES: Contract = Contract {
    id: "session.files",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SessionFilesResponse",
    method: "GET",
    path: "/session/{sessionID}/files",
    tags: &["session"],
    summary: "获取会话已跟踪文件列表",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionFilesPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "会话已跟踪文件列表（路径 + 大小 + 读取时间）",
        schema: Some(Schema::of::<SessionFilesResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "get",
    },
};
