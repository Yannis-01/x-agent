use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::log::LogUploadBody;
use core_wire::responses::log::LogUploadResponse200;

/// `POST /log/upload` — Upload session runtime logs.
pub const LOG_UPLOAD: Contract = Contract {
    id: "log.upload",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<LogUploadBody>("LogUploadRequest", true),
    responseType: "LogUploadResponse",
    method: "POST",
    path: "/log/upload",
    tags: &["log"],
    summary: "Upload session runtime logs",
    description: Some(
        "Uploads session runtime logs (debug logs + .jsonl session files) to the enterprise log platform (codeAgentOps).",
    ),
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Log upload result",
        schema: Some(Schema::derived::<LogUploadResponse200>()),
    },
    capability: Capability {
        resource: "log",
        action: "upload",
    },
};
