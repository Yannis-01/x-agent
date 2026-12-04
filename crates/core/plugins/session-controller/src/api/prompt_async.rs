//! `POST /api/v2/session/{session_id}/prompt_async`：受理一条输入并返回受理回执。

use super::{
    ApiResult, Generation, MAX_PROMPT_BYTES, agent_error, error_response, problem, read_json,
    runtime_unavailable, unauthenticated, valid_session_id,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentId, AgentOptions, Prompt, PromptPart, RunAgentReceipt, RunAgentRequest, RunDisposition,
};
use axum::{
    Json,
    body::Body,
    extract::{Extension, Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::prompt::{
    PromptAsyncRequest, PromptAsyncRequestPartsItem, SessionPromptAsyncQuery,
};
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use std::sync::Arc;

/// v2 输入片段无法构成一次模型输入。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PromptInputError {
    EmptyParts,
    EmptyText,
}

/// 把 v2 parts 映射成 Runtime 的输入：文本用于本轮消息，其余片段原样透传。
fn prompt_from_parts(parts: Vec<PromptAsyncRequestPartsItem>) -> Result<Prompt, PromptInputError> {
    if parts.is_empty() {
        return Err(PromptInputError::EmptyParts);
    }
    let mut text_fragments = Vec::new();
    let mut prompt_parts = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            PromptAsyncRequestPartsItem::Text(part) => {
                if !part.text.trim().is_empty() {
                    text_fragments.push(part.text.clone());
                }
                prompt_parts.push(PromptPart::Text { text: part.text });
            }
            PromptAsyncRequestPartsItem::File(part) => prompt_parts.push(PromptPart::File {
                id: part.id,
                media_type: part.mime,
                filename: part.filename,
                url: part.url,
                source: part.source,
            }),
            PromptAsyncRequestPartsItem::Agent(part) => prompt_parts.push(PromptPart::Agent {
                name: part.name,
                prompt: part.prompt,
                extras: part.additional_properties,
            }),
            PromptAsyncRequestPartsItem::Subtask(part) => prompt_parts.push(PromptPart::Subtask {
                description: part.description,
                extras: part.additional_properties,
            }),
        }
    }
    if text_fragments.is_empty() {
        return Err(PromptInputError::EmptyText);
    }
    Ok(Prompt {
        text: text_fragments.join("\n"),
        parts: prompt_parts,
    })
}

/// 把 Runtime 受理事实投影成 v2 回执；缺失字段按契约留空。
fn accepted_prompt_response(
    session_id: &str,
    workspace: Option<&str>,
    requested_message_id: Option<&str>,
    receipt: RunAgentReceipt,
) -> AcceptedPromptResponse {
    let submission_id = receipt.submission_id.to_string();
    let (status, prompt_id, message_id, command_uuid) = match receipt.disposition {
        RunDisposition::Started { run_id } => (
            AcceptedPromptResponseStatus::Started,
            run_id.to_string(),
            requested_message_id
                .map(str::to_owned)
                .unwrap_or_else(|| submission_id.clone()),
            None,
        ),
        RunDisposition::Queued { .. } => (
            AcceptedPromptResponseStatus::Queued,
            String::new(),
            String::new(),
            Some(submission_id),
        ),
    };
    AcceptedPromptResponse {
        session_id: session_id.to_owned(),
        prompt_id,
        message_id,
        status,
        workspace_id: workspace.unwrap_or("workspace-local").to_owned(),
        command_uuid,
    }
}

/// 校验输入与实例配置，把 v2 parts 交给 Runtime 受理；会话由 Runtime 获取，不存在时创建。
async fn submit_prompt(
    generation: &Generation,
    session_id: &str,
    request_query: SessionPromptAsyncQuery,
    prompt_request: PromptAsyncRequest,
) -> ApiResult<AcceptedPromptResponse> {
    if !valid_session_id(session_id) {
        return Err(Box::new(problem("validation", "invalid session id", false)));
    }
    let prompt = prompt_from_parts(prompt_request.parts).map_err(|error| {
        let detail = match error {
            PromptInputError::EmptyParts => "prompt parts must not be empty",
            PromptInputError::EmptyText => "prompt text must not be empty",
        };
        Box::new(problem("validation", detail, false))
    })?;
    // 同一会话复用实例时配置必须一致；这里只给确定性默认值，不覆盖模型与工具策略。
    let options = AgentOptions::new(AgentId::new(session_id.to_owned()), "assistant");
    let request = RunAgentRequest::new(SessionId::from(session_id.to_owned()), prompt, options);
    let receipt = generation
        .runtime
        .api
        .run_agent(request)
        .await
        .map_err(agent_error)?;
    Ok(accepted_prompt_response(
        session_id,
        request_query.workspace.as_deref(),
        prompt_request.message_id.as_deref(),
        receipt,
    ))
}

/// prompt_async 的 HTTP 边界：只做提取，协议映射交给 `submit_prompt`。
///
/// `generation` 是注册路由时绑定的本次代次依赖；代次已退役时由调用方传入 `None`。
/// 请求体按上限读取后才解码，解码失败时不向调用方转述原因。
pub async fn prompt_async(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    Path(session_id): Path<String>,
    Query(request_query): Query<SessionPromptAsyncQuery>,
    body: Body,
) -> Response {
    let prompt_request: PromptAsyncRequest = match read_json(body, MAX_PROMPT_BYTES).await {
        Ok(request) => request,
        Err(error) => return error_response(error),
    };
    // 调用者身份只由宿主在凭据检查通过后写入；没有身份说明请求未经宿主鉴别。
    if principal.is_none() {
        return error_response(Box::new(unauthenticated()));
    }
    let Some(generation) = generation else {
        return error_response(Box::new(runtime_unavailable()));
    };
    match submit_prompt(&generation, &session_id, request_query, prompt_request).await {
        Ok(receipt) => (StatusCode::ACCEPTED, Json(receipt)).into_response(),
        Err(error) => error_response(error),
    }
}
