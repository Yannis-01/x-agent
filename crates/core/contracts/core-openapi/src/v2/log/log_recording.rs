use crate::{Auth, Response, SdkContract};
use core_wire::requests::log::LogRecordingQuery;
use core_wire::responses::log::LogRecordingResponse;

/// `GET /log/recording` — 读取 HTTP 录制条目。
pub const LOG_RECORDING: SdkContract = SdkContract::v2("log.recording")
    .get("/log/recording")
    .public()
    .auth(Auth::scope("server:read"))
    .query::<LogRecordingQuery>()
    .tags(&["log"])
    .summary("读取 HTTP 录制条目")
    .description(
        "读取 HTTP 请求录制文件（JSONL）并逐行解析返回。未开启录制（无录制文件）时返回空列表。",
    )
    .returns(Response::json::<LogRecordingResponse>(
        200,
        "LogRecordingResponse",
        "录制条目列表（JSONL 解析）",
    ));
