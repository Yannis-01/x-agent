use crate::{Auth, Response, SdkContract};
use core_wire::events::update::UpdatePrepareEvent;

/// `POST /update/prepare` — 准备更新（SSE 流式返回下载进度 + 完成帧）。
pub const UPDATE_PREPARE: SdkContract = SdkContract::v2("update.prepare")
    .post("/update/prepare")
    .public()
    .auth(Auth::scope("update:write"))
    .tags(&["update"])
    .summary("准备更新（SSE 流式返回下载进度 + 完成帧）")
    .returns(Response::sse::<UpdatePrepareEvent>(200, "UpdatePrepareEvent", "Server-sent event 流：每帧 data 为 UpdatePrepareProgressFrame（下载进度）或 UpdatePrepareCompleteFrame（完成帧，流的最后一帧）"));
