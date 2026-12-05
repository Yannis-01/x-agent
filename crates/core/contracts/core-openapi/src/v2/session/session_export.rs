use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionExportBody;
use core_wire::requests::session::SessionExportPath;
use core_wire::requests::session::SessionExportQuery;
use core_wire::responses::session::SessionExportResponse200;

/// `POST /session/{sessionID}/export` — Export session messages as plain text file.
pub const SESSION_EXPORT: Contract = Contract {
    id: "session.export",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionExportBody>("ExportRequest", true),
    responseType: "ExportResponse",
    method: "POST",
    path: "/session/{sessionID}/export",
    tags: &["session"],
    summary: "Export session messages as plain text file",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<SessionExportPath>()),
    querySchema: Some(Schema::derived::<SessionExportQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Export result with file path and metadata",
        schema: Some(Schema::derived::<SessionExportResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "export",
    },
};
