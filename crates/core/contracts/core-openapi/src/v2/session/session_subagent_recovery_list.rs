use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionSubagentRecoveryListPath;
use core_wire::requests::session::SessionSubagentRecoveryListQuery;
use core_wire::responses::session::SessionSubagentRecoveryListResponse200;

/// `GET /session/{sessionID}/subagent-recovery/candidates` — Scan for recoverable subagent candidates.
pub const SESSION_SUBAGENT_RECOVERY_LIST: SdkContract =
    SdkContract::v2("session.subagent_recovery_list")
        .get("/session/{sessionID}/subagent-recovery/candidates")
        .internal()
        .auth(Auth::scope("sessions:read"))
        .path_params::<SessionSubagentRecoveryListPath>()
        .query::<SessionSubagentRecoveryListQuery>()
        .tags(&["session"])
        .capability("session", "subagent_recovery_scan")
        .client_method("scanSubagentRecoveryCandidates")
        .summary("Scan for recoverable subagent candidates")
        .returns(Response::json_schema(
            200,
            "RecoveryCandidateArray",
            "Array of recovery candidates",
            Schema::for_alias::<SessionSubagentRecoveryListResponse200, _>(
                core_wire::responses::session::RecoveryCandidateArraySchema,
            ),
        ));
