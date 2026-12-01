#[doc = "prompt 当前状态"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PromptStatusResponseStatus {
    #[serde(rename = "pending")]
    Pending,
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "aborted")]
    Aborted,
}

#[doc = "PromptStatusResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PromptStatusResponse {
    #[doc = "prompt 当前状态"]
    pub status: PromptStatusResponseStatus,
    #[doc = "prompt 结果（assistant 响应文本，status=completed 时有值）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub result: Option<String>,
    #[doc = "错误信息（status=error 时有值）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<String>,
}

#[doc = "queued=主 agent 忙已入队（附 commandUuid）；started=空闲已启动（附 promptId）。容量不足走 409 错误，不出现在成功响应里"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum AcceptedPromptResponseStatus {
    #[serde(rename = "queued")]
    Queued,
    #[serde(rename = "started")]
    Started,
}

#[doc = "AcceptedPromptResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct AcceptedPromptResponse {
    #[doc = "会话 ID"]
    pub session_id: String,
    #[doc = "仅 status=started 返回，其余为空串"]
    pub prompt_id: String,
    #[doc = "仅 status=started 返回，其余为空串"]
    pub message_id: String,
    #[doc = "queued=主 agent 忙已入队（附 commandUuid）；started=空闲已启动（附 promptId）。容量不足走 409 错误，不出现在成功响应里"]
    pub status: AcceptedPromptResponseStatus,
    #[doc = "工作区 ID"]
    pub workspace_id: String,
    #[doc = "队列条目唯一凭据，仅 status=queued 返回；撤销（preempt_cancel）与消费通知事件均以此键对账"]
    #[schemars(required)]
    #[serde(
        rename = "commandUuid",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub command_uuid: Option<String>,
}

#[doc = "removed=false 时返回：consumed=已被消费（已进模型上下文）；not_found=uuid 无匹配（非法/重复撤销）"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PreemptCancelResultReason {
    #[serde(rename = "consumed")]
    Consumed,
    #[serde(rename = "not_found")]
    NotFound,
}

#[doc = "PreemptCancelResult"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PreemptCancelResult {
    #[doc = "对应入参的队列条目 uuid"]
    #[serde(rename = "commandUuid")]
    pub command_uuid: String,
    #[doc = "true=仍在队列且已删除，未被消费"]
    pub removed: bool,
    #[doc = "removed=false 时返回：consumed=已被消费（已进模型上下文）；not_found=uuid 无匹配（非法/重复撤销）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reason: Option<PreemptCancelResultReason>,
}

#[doc = "PreemptCancelResponse"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PreemptCancelResponse {
    #[doc = "与入参 commandUuids 按序一一对应"]
    pub results: Vec<crate::responses::prompt::PreemptCancelResult>,
}

#[doc = "GET /session/{sessionID}/prompt/{promptID}/status (`session.prompt_status`). 200 application/json. prompt 运行状态"]
pub type SessionPromptStatusResponse200 = crate::responses::prompt::PromptStatusResponse;

#[doc = "POST /session/{sessionID}/abort (`session.abort`). 200 application/json. 中止结果"]
pub type SessionAbortResponse200 = crate::responses::instance::BooleanResponse;

#[doc = "POST /session/{sessionID}/prompt_async (`session.prompt_async`)."]
pub type SessionPromptAsyncResponse204 = ();

#[doc = "POST /session/{sessionID}/prompt_async (`session.prompt_async`). 202 application/json. 已接受的 prompt，返回 promptId 供客户端追踪"]
pub type SessionPromptAsyncResponse202 = crate::responses::prompt::AcceptedPromptResponse;

#[doc = "POST /session/{sessionID}/preempt_cancel (`session.preempt_cancel`). 200 application/json. 逐条撤销结果"]
pub type SessionPreemptCancelResponse200 = crate::responses::prompt::PreemptCancelResponse;
