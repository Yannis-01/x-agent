use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionAddWorkingDirectoryBody;
use core_wire::requests::session::SessionAddWorkingDirectoryPath;
use core_wire::requests::session::SessionAddWorkingDirectoryQuery;
use core_wire::responses::session::SessionAddWorkingDirectoryResponse200;

/// `POST /session/{sessionID}/working-directory` — 添加额外工作目录。
pub const SESSION_ADD_WORKING_DIRECTORY: Contract = Contract {
    id: "session.addWorkingDirectory",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionAddWorkingDirectoryBody>(
        "WorkingDirectoryAddRequest",
        true,
    ),
    responseType: "WorkingDirectoryList",
    method: "POST",
    path: "/session/{sessionID}/working-directory",
    tags: &["session"],
    summary: "添加额外工作目录",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionAddWorkingDirectoryPath>()),
    querySchema: Some(Schema::derived::<SessionAddWorkingDirectoryQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "更新后的工作目录列表",
        schema: Some(Schema::derived::<SessionAddWorkingDirectoryResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "update",
    },
};
