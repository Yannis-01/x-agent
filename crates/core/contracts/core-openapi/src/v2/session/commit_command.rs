use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::CommitCommandBody;
use core_wire::requests::session::CommitCommandPath;
use core_wire::responses::session::CommitCommandResponse200;

/// `POST /session/{sessionID}/commit` — Execute /commit command (rule management or build commit prompt).
pub const COMMIT_COMMAND: Contract = Contract {
    id: "commit.command",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<CommitCommandBody>("CommitCommandBody", true),
    responseType: "CommitCommandResponse200",
    method: "POST",
    path: "/session/{sessionID}/commit",
    tags: &["session"],
    summary: "Execute /commit command (rule management or build commit prompt)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<CommitCommandPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Commit command result (text or forwardToModel)",
        schema: Some(Schema::derived::<CommitCommandResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "commit_command",
    },
};
