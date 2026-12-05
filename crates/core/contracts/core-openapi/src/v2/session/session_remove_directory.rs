use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionRemoveDirectoryBody;
use core_wire::requests::session::SessionRemoveDirectoryPath;
use core_wire::requests::session::SessionRemoveDirectoryQuery;
use core_wire::responses::session::SessionRemoveDirectoryResponse200;

/// `DELETE /session/{sessionID}/working-directory` — 删除额外工作目录。
pub const SESSION_REMOVE_DIRECTORY: Contract = Contract {
    id: "session.remove_directory",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionRemoveDirectoryBody>(
        "WorkingDirectoryRemoveRequest",
        true,
    ),
    responseType: "WorkingDirectoryList",
    method: "DELETE",
    path: "/session/{sessionID}/working-directory",
    tags: &["session"],
    summary: "删除额外工作目录",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionRemoveDirectoryPath>()),
    querySchema: Some(Schema::derived::<SessionRemoveDirectoryQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "删除后的剩余工作目录列表",
        schema: Some(Schema::derived::<SessionRemoveDirectoryResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "update",
    },
};
