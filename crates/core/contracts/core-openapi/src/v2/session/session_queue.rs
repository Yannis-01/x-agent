//! V2 队列只登记压缩意图，实际执行沿用 summarize。
use crate::{Auth, Body, Response, Schema, SdkContract};
use core_wire::requests::session::{SessionSummarizeBody, SessionSummarizePath};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueItemPath {
    // 会话标识。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    // 被撤销的排队项。
    pub id: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum QueueRequest {
    /// 手动命令，不接受运行标识或内部输入。
    Command {
        /// 命令名称。
        name: QueueCommand,
        /// 执行阶段需匹配的业务参数。
        arguments: SessionSummarizeBody,
    },
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum QueueCommand {
    /// 手动压缩。
    Compact,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueReceipt {
    /// 服务端生成的命令标识。
    pub command_uuid: String,
    /// 当前主体可见的排位。
    pub position: Option<usize>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    /// 客户端可见的工作标识。
    pub command_uuid: String,
    /// 输入或命令。
    pub kind: String,
    /// 命令名称，输入时为空。
    pub name: Option<String>,
    /// 当前排队状态。
    pub status: String,
    /// 可公开的展示文本。
    pub text: Option<String>,
    /// 入队时间（Unix 毫秒）。
    pub queued_at_ms: u64,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueResponse {
    /// 当前主体可见的排队项。
    pub items: Vec<QueueItem>,
    /// 等待客户端执行的命令标识。
    pub ready_command: Option<String>,
    /// 会话队列版本。
    pub revision: u64,
}

pub const SESSION_QUEUE_LIST: SdkContract = SdkContract::v2("session.queue.list")
    .get("/session/{sessionID}/queue")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionSummarizePath>()
    .tags(&["session"])
    .summary("查看会话等待队列")
    .returns(Response::json::<QueueResponse>(
        200,
        "SessionQueueResponse",
        "当前队列",
    ));

pub const SESSION_QUEUE_ENQUEUE: SdkContract = SdkContract::v2("session.queue.enqueue")
    .post("/session/{sessionID}/queue")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionSummarizePath>()
    .body(Body::required_json::<QueueRequest>("SessionQueueRequest"))
    .tags(&["session"])
    .summary("登记手动压缩命令")
    .returns(Response::json::<QueueReceipt>(
        202,
        "SessionQueueReceipt",
        "已排队",
    ));

pub const SESSION_QUEUE_REMOVE: SdkContract = SdkContract::v2("session.queue.remove")
    .delete("/session/{sessionID}/queue/{id}")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<QueueItemPath>()
    .tags(&["session"])
    .summary("撤销未领取的排队项")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "已撤销",
        Schema::for_alias::<bool, _>(core_wire::responses::instance::BooleanResponseSchema),
    ));
