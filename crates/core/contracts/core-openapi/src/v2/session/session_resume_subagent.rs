use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionResumeSubagentBody;
use core_wire::requests::session::SessionResumeSubagentPath;
use core_wire::requests::session::SessionResumeSubagentQuery;
use core_wire::responses::session::SessionResumeSubagentResponse200;

/// `POST /session/{sessionID}/subagent-recovery` — Execute subagent recovery.
pub const SESSION_RESUME_SUBAGENT: SdkContract = SdkContract::v2("session.resumeSubagent")
    .post("/session/{sessionID}/subagent-recovery")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionResumeSubagentPath>()
    .query::<SessionResumeSubagentQuery>()
    .body(Body::required_json::<SessionResumeSubagentBody>(
        "SubagentRecoveryRequest",
    ))
    .tags(&["session"])
    .capability("session", "subagent_recovery")
    .summary("Execute subagent recovery")
    .returns(Response::json::<SessionResumeSubagentResponse200>(
        200,
        "RecoveryPipelineResult",
        "Recovery pipeline result",
    ));
