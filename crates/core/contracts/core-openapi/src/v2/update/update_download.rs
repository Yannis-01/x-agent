use crate::{Auth, Body, Response, SdkContract};
use core_wire::events::update::UpdateDownloadEvent200TextEventStream;
use core_wire::requests::update::UpdateDownloadBody;

/// `POST /update/download` — 下载安装包（SSE 流式返回下载进度）。
pub const UPDATE_DOWNLOAD: SdkContract = SdkContract::v2("update.download")
    .post("/update/download")
    .internal()
    .auth(Auth::scope("update:write"))
    .body(Body::required_json::<UpdateDownloadBody>("UpdateDownloadRequest"))
    .tags(&["update"])
    .summary("下载安装包（SSE 流式返回下载进度）")
    .returns(Response::sse::<UpdateDownloadEvent200TextEventStream>(200, "UpdateDownloadEvent", "Server-sent event 流：每帧 data 为 UpdateDownloadProgressFrame（下载进度）或 UpdateDownloadCompleteFrame（下载完成，含本地路径，流的最后一帧）"));
