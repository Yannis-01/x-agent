use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionAddWorkingDirectoryPath;
use core_wire::requests::session::SessionAddWorkingDirectoryQuery;
use core_wire::responses::session::WorkingDirectoryList;

/// `GET /session/{sessionID}/working-directory` — 获取工作目录列表。
pub const SESSION_GET_WORKING_DIRECTORIES: Contract = Contract {
    id: "session.getWorkingDirectories",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkingDirectoryList",
    method: "GET",
    path: "/session/{sessionID}/working-directory",
    tags: &["session"],
    summary: "获取工作目录列表",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionAddWorkingDirectoryPath>()),
    querySchema: Some(Schema::of::<SessionAddWorkingDirectoryQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "当前工作目录列表",
        schema: Some(Schema::of::<WorkingDirectoryList>()),
    },
    capability: Capability {
        resource: "session",
        action: "read",
    },
};
