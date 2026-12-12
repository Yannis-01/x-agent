use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::log::LogUploadBody;
use core_wire::responses::log::LogUploadResponse200;

/// `POST /log/upload` — Upload session runtime logs.
pub const LOG_UPLOAD: SdkContract = SdkContract::v2("log.upload")
    .post("/log/upload")
    .internal()
    .auth(Auth::root())
    .body(Body::required_json::<LogUploadBody>("LogUploadRequest"))
    .tags(&["log"])
    .summary("Upload session runtime logs")
    .description("Uploads session runtime logs (debug logs + .jsonl session files) to the enterprise log platform (codeAgentOps).")
    .returns(Response::json::<LogUploadResponse200>(200, "LogUploadResponse", "Log upload result"));
