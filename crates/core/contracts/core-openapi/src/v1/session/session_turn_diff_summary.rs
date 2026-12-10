//! `GET /session/{sessionID}/turn-diffs/summary` 的 OpenAPI 契约。

use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionTurnDiffSummaryPath;
use core_wire::requests::session::SessionTurnDiffSummaryQuery;
use core_wire::responses::session::SessionTurnDiffSummaryResponse200;
use core_wire::responses::session::TurnDiffSummaryArraySchema;

/// 会话按轮次分组的文件 diff 摘要。
pub const SESSION_TURN_DIFF_SUMMARY: Contract = Contract {
    id: "session.turnDiffSummary",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TurnDiffSummaryArray",
    method: "GET",
    path: "/session/{sessionID}/turn-diffs/summary",
    tags: &["session"],
    summary: "获取会话按轮次分组的文件 diff 摘要",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionTurnDiffSummaryPath>()),
    querySchema: Some(Schema::of::<SessionTurnDiffSummaryQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "按 user 消息分轮的文件 diff 摘要（不含 files/hunks）",
        schema: Some(Schema::for_alias::<SessionTurnDiffSummaryResponse200, _>(
            TurnDiffSummaryArraySchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "turnDiffSummary",
    },
};
