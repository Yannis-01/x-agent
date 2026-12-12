use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionExportBody;
use core_wire::requests::session::SessionExportPath;
use core_wire::requests::session::SessionExportQuery;
use core_wire::responses::session::SessionExportResponse200;

/// `POST /session/{sessionID}/export` — Export session messages as plain text file.
pub const SESSION_EXPORT: SdkContract = SdkContract::v2("session.export")
    .post("/session/{sessionID}/export")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionExportPath>()
    .query::<SessionExportQuery>()
    .body(Body::required_json::<SessionExportBody>("ExportRequest"))
    .tags(&["session"])
    .summary("Export session messages as plain text file")
    .returns(Response::json::<SessionExportResponse200>(
        200,
        "ExportResponse",
        "Export result with file path and metadata",
    ));
