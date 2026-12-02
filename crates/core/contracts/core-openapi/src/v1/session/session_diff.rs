use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionDiffPath;
use core_wire::requests::session::SessionDiffQuery;
use core_wire::responses::session::SessionDiffResponse200;

pub const SESSION_DIFF: Contract = Contract {
    id: "session.diff",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SnapshotFileDiffArray",
    method: "GET",
    path: "/session/{sessionID}/diff",
    tags: &["session"],
    summary: "获取会话 diff",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionDiffPath>()),
    querySchema: Some(Schema::of::<SessionDiffQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "会话 diff",
        schema: Some(Schema::for_alias::<SessionDiffResponse200, _>(
            core_wire::responses::session::SnapshotFileDiffArraySchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "diff",
    },
};
