//! `GET /session/{sessionID}/turn-diffs` 的 OpenAPI 契约。

use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionTurnDiffsPath;
use core_wire::requests::session::SessionTurnDiffsQuery;
use core_wire::responses::session::SessionTurnDiffsResponse200;
use core_wire::responses::session::TurnDiffArraySchema;

/// 会话按轮次分组的文件 diff。
pub const SESSION_TURN_DIFFS: SdkContract = SdkContract::v1("session.turnDiffs")
    .get("/session/{sessionID}/turn-diffs")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionTurnDiffsPath>()
    .query::<SessionTurnDiffsQuery>()
    .tags(&["session"])
    .summary("获取会话按轮次分组的文件 diff")
    .returns(Response::json_schema(
        200,
        "TurnDiffArray",
        "按 user 消息分轮的文件 diff（含 hunk）",
        Schema::for_alias::<SessionTurnDiffsResponse200, _>(TurnDiffArraySchema),
    ));
