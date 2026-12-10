//! `POST /api/v2/session/{session_id}/prompt_async`：受理一条输入并返回受理回执。

use super::{
    ApiResult, Generation, MAX_PROMPT_BYTES, agent_error, error_response, problem, read_json,
    runtime_unavailable, unauthenticated, valid_session_id,
};
use crate::agent_definition::{self, DefinitionError};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentId, AgentOptions, ModelRef, Prompt, PromptPart, RunAgentReceipt, RunAgentRequest,
    RunDisposition, ToolPolicy,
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
use core_wire::ErrorResponse;
use core_wire::requests::prompt::{
    PromptAsyncRequest, PromptAsyncRequestPartsItem, SessionPromptAsyncQuery,
};
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use std::collections::BTreeMap;
use std::sync::Arc;
use subagent_management_contracts::AgentCatalogError;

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

/// 归一化工具名单：去首尾空白、丢弃空名、排序去重。
fn tool_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names = names
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

/// 把 v2 的工具开关表与白名单合并成实例的工具策略。
///
/// `allowedTools` 提供白名单时以它为准（空列表表示禁用全部工具）；`tools` 里显式为
/// `false` 的工具进入黑名单，黑名单覆盖白名单。只给 `tools` 时，被显式启用的工具构成
/// 白名单，未提及的工具按禁用处理。两者都未提供时返回 `None`，沿用运行时默认策略。
fn tool_policy(
    tools: Option<BTreeMap<String, bool>>,
    allowed_tools: Option<Vec<String>>,
) -> Option<ToolPolicy> {
    let mut enabled = Vec::new();
    let mut denied = Vec::new();
    for (name, on) in tools.unwrap_or_default() {
        if on {
            enabled.push(name);
        } else {
            denied.push(name);
        }
    }
    let allow = allowed_tools
        .map(tool_names)
        .or_else(|| (!enabled.is_empty()).then(|| tool_names(enabled)));
    let deny = tool_names(denied);
    if allow.is_none() && deny.is_empty() {
        return None;
    }
    Some(ToolPolicy { allow, deny })
}

/// v2 的 `agent` 选择实例类型；未指定或纯空白时保留空标签，不合成默认类型。
fn agent_type(agent: Option<String>) -> String {
    agent
        .map(|agent| agent.trim().to_owned())
        .unwrap_or_default()
}

/// 有 `agent` 时按名称从定义目录取定义并合并进实例配置。
///
/// 没有 `agent` 时保持标签语义：不查目录，也不给实例补任何定义配置。目录里没有这个名称
/// 属于请求可修正的问题，按 `validation` 拒绝；目录与选模服务缺席属于宿主能力问题，按
/// `unavailable` 拒绝。目录给出的原文不向调用方转述。
fn apply_definition(
    generation: &Generation,
    session_id: &str,
    options: &mut AgentOptions,
) -> ApiResult<()> {
    if options.agent_type.is_empty() {
        return Ok(());
    }
    let catalog = generation
        .catalog
        .as_ref()
        .ok_or_else(|| definition_error(DefinitionError::CatalogueNotMounted))?;
    let definition = catalog
        .get(&options.agent_type)
        .map_err(|error| match error {
            AgentCatalogError::NotFound(_) => definition_error(DefinitionError::UnknownType),
            _ => definition_error(DefinitionError::CatalogueUnavailable),
        })?;
    agent_definition::apply(
        options,
        session_id,
        &definition,
        generation.selector.as_deref(),
    )
    .map_err(definition_error)
}

/// 定义查询与翻译失败按稳定错误码映射：请求可修正的问题用 `validation`，
/// 宿主能力缺席用 `unavailable`。
fn definition_error(error: DefinitionError) -> Box<ErrorResponse> {
    let (code, detail, retryable) = match error {
        DefinitionError::UnknownType => ("validation", "unknown agent type", false),
        DefinitionError::CatalogueNotMounted => (
            "unavailable",
            "the agent definition catalogue is not mounted",
            true,
        ),
        DefinitionError::CatalogueUnavailable => (
            "unavailable",
            "the agent definition catalogue is unavailable",
            true,
        ),
        DefinitionError::ModelInvalid => (
            "validation",
            "agent definition model must name a provider",
            false,
        ),
        DefinitionError::ModelUnavailable => (
            "unavailable",
            "the agent definition model cannot be resolved",
            true,
        ),
    };
    Box::new(problem(code, detail, retryable))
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
    let PromptAsyncRequest {
        parts,
        tools,
        allowed_tools,
        agent,
        model,
        ..
    } = prompt_request;
    let prompt = prompt_from_parts(parts).map_err(|error| {
        let detail = match error {
            PromptInputError::EmptyParts => "prompt parts must not be empty",
            PromptInputError::EmptyText => "prompt text must not be empty",
        };
        Box::new(problem("validation", detail, false))
    })?;
    // 同一会话复用实例时配置必须一致，因此这里只映射请求里能稳定表达的项；
    // 系统提示词等仍由运行时补全，模型未传时留空，由模型服务解析。
    let mut options = AgentOptions::new(AgentId::new(session_id.to_owned()), "main");
    options.agent_type = agent_type(agent);
    options.model = model.map(|model| ModelRef::new(model.provider_id, model.model_id));
    options.tool_policy = tool_policy(tools, allowed_tools);
    // 有 `agent` 时实例配置由定义补全：系统提示、工具约束与模型都从这里带进 Runtime。
    apply_definition(generation, session_id, &mut options)?;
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
