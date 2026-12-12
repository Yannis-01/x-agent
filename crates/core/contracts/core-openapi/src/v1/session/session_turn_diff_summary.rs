//! `GET /session/{sessionID}/turn-diffs/summary` 的 OpenAPI 契约。

use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionTurnDiffSummaryPath;
use core_wire::requests::session::SessionTurnDiffSummaryQuery;
use core_wire::responses::session::SessionTurnDiffSummaryResponse200;
use core_wire::responses::session::TurnDiffSummaryArraySchema;

/// 会话按轮次分组的文件 diff 摘要。
pub const SESSION_TURN_DIFF_SUMMARY: SdkContract = SdkContract::v1("session.turnDiffSummary")
    .get("/session/{sessionID}/turn-diffs/summary")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionTurnDiffSummaryPath>()
    .query::<SessionTurnDiffSummaryQuery>()
    .tags(&["session"])
    .summary("获取会话按轮次分组的文件 diff 摘要")
    .returns(Response::json_schema(
        200,
        "TurnDiffSummaryArray",
        "按 user 消息分轮的文件 diff 摘要（不含 files/hunks）",
        Schema::for_alias::<SessionTurnDiffSummaryResponse200, _>(TurnDiffSummaryArraySchema),
    ));
