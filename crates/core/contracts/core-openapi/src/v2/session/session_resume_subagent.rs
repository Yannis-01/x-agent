use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionResumeSubagentBody;
use core_wire::requests::session::SessionResumeSubagentPath;
use core_wire::requests::session::SessionResumeSubagentQuery;
use core_wire::responses::session::SessionResumeSubagentResponse200;

/// `POST /session/{sessionID}/subagent-recovery` — Execute subagent recovery.
pub const SESSION_RESUME_SUBAGENT: Contract = Contract {
    id: "session.resumeSubagent",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<SessionResumeSubagentBody>("SubagentRecoveryRequest", true),
    responseType: "RecoveryPipelineResult",
    method: "POST",
    path: "/session/{sessionID}/subagent-recovery",
    tags: &["session"],
    summary: "Execute subagent recovery",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<SessionResumeSubagentPath>()),
    querySchema: Some(Schema::derived::<SessionResumeSubagentQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Recovery pipeline result",
        schema: Some(Schema::derived::<SessionResumeSubagentResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "subagent_recovery",
    },
};
