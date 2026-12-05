use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::events::update::UpdateDownloadEvent200TextEventStream;
use core_wire::requests::update::UpdateDownloadBody;

/// `POST /update/download` — 下载安装包（SSE 流式返回下载进度）。
pub const UPDATE_DOWNLOAD: Contract = Contract {
    id: "update.download",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<UpdateDownloadBody>("UpdateDownloadRequest", true),
    responseType: "UpdateDownloadEvent",
    method: "POST",
    path: "/update/download",
    tags: &["update"],
    summary: "下载安装包（SSE 流式返回下载进度）",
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
        description: "Server-sent event 流：每帧 data 为 UpdateDownloadProgressFrame（下载进度）或 UpdateDownloadCompleteFrame（下载完成，含本地路径，流的最后一帧）",
        schema: Some(Schema::derived::<UpdateDownloadEvent200TextEventStream>()),
    },
    capability: Capability {
        resource: "update",
        action: "download",
    },
};
