//! `GET /session/{sessionID}/turn-diffs` 的 OpenAPI 契约。

use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionTurnDiffsPath;
use core_wire::requests::session::SessionTurnDiffsQuery;
use core_wire::responses::session::SessionTurnDiffsResponse200;
use core_wire::responses::session::TurnDiffArraySchema;

/// 会话按轮次分组的文件 diff。
pub const SESSION_TURN_DIFFS: Contract = Contract {
    id: "session.turnDiffs",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TurnDiffArray",
    method: "GET",
    path: "/session/{sessionID}/turn-diffs",
    tags: &["session"],
    summary: "获取会话按轮次分组的文件 diff",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionTurnDiffsPath>()),
    querySchema: Some(Schema::of::<SessionTurnDiffsQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "按 user 消息分轮的文件 diff（含 hunk）",
        schema: Some(Schema::for_alias::<SessionTurnDiffsResponse200, _>(
            TurnDiffArraySchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "turnDiffs",
    },
};
