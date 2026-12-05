use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionSubagentRecoveryListPath;
use core_wire::requests::session::SessionSubagentRecoveryListQuery;
use core_wire::responses::session::SessionSubagentRecoveryListResponse200;

/// `GET /session/{sessionID}/subagent-recovery/candidates` — Scan for recoverable subagent candidates.
pub const SESSION_SUBAGENT_RECOVERY_LIST: Contract = Contract {
    id: "session.subagent_recovery_list",
    visibility: "internal",
    clientMethod: Some("scanSubagentRecoveryCandidates"),
    requestType: RequestType::Void,
    responseType: "RecoveryCandidateArray",
    method: "GET",
    path: "/session/{sessionID}/subagent-recovery/candidates",
    tags: &["session"],
    summary: "Scan for recoverable subagent candidates",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<SessionSubagentRecoveryListPath>()),
    querySchema: Some(Schema::derived::<SessionSubagentRecoveryListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Array of recovery candidates",
        schema: Some(
            Schema::for_alias::<SessionSubagentRecoveryListResponse200, _>(
                core_wire::responses::session::RecoveryCandidateArraySchema,
            ),
        ),
    },
    capability: Capability {
        resource: "session",
        action: "subagent_recovery_scan",
    },
};
