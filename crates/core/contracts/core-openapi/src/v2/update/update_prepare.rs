use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::events::update::UpdatePrepareEvent;

/// `POST /update/prepare` — 准备更新（SSE 流式返回下载进度 + 完成帧）。
pub const UPDATE_PREPARE: Contract = Contract {
    id: "update.prepare",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "UpdatePrepareEvent",
    method: "POST",
    path: "/update/prepare",
    tags: &["update"],
    summary: "准备更新（SSE 流式返回下载进度 + 完成帧）",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("update:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "sse",
        status: 200,
        description: "Server-sent event 流：每帧 data 为 UpdatePrepareProgressFrame（下载进度）或 UpdatePrepareCompleteFrame（完成帧，流的最后一帧）",
        schema: Some(Schema::of::<UpdatePrepareEvent>()),
    },
    capability: Capability {
        resource: "update",
        action: "prepare",
    },
};
