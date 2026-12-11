use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::CommitCommandBody;
use core_wire::requests::session::CommitCommandPath;
use core_wire::responses::session::CommitCommandResponse200;

/// `POST /session/{sessionID}/commit` — Execute /commit command (rule management or build commit prompt).
pub const COMMIT_COMMAND: SdkContract = SdkContract::v2("commit.command")
    .post("/session/{sessionID}/commit")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<CommitCommandPath>()
    .body(Body::required_json::<CommitCommandBody>(
        "CommitCommandBody",
    ))
    .tags(&["session"])
    .capability("session", "commit_command")
    .summary("Execute /commit command (rule management or build commit prompt)")
    .returns(Response::json::<CommitCommandResponse200>(
        200,
        "CommitCommandResponse200",
        "Commit command result (text or forwardToModel)",
    ));
