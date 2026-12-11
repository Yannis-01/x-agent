use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::log::LogRecordingQuery;
use core_wire::responses::log::LogRecordingResponse;

/// `GET /log/recording` — 读取 HTTP 录制条目。
pub const LOG_RECORDING: Contract = Contract {
    id: "log.recording",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "LogRecordingResponse",
    method: "GET",
    path: "/log/recording",
    tags: &["log"],
    summary: "读取 HTTP 录制条目",
    description: Some(
        "读取 HTTP 请求录制文件（JSONL）并逐行解析返回。未开启录制（无录制文件）时返回空列表。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("server:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<LogRecordingQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "录制条目列表（JSONL 解析）",
        schema: Some(Schema::of::<LogRecordingResponse>()),
    },
    capability: Capability {
        resource: "log",
        action: "recording",
    },
};
