//! context-prompt-optimize 的 HTTP 入口：`POST /api/v2/global/optimize-prompt`。
//!
//! 端点契约见 `core-openapi` 的 v2 定义（`global.optimizePrompt`）：请求体是
//! `core_wire::requests::global::GlobalOptimizePromptBody`（= `SessionOptimizePromptRequest`，
//! 字段 `prompt`、`conversationContext`），200 响应是
//! `core_wire::responses::global::OptimizePromptResponse`（`result` / `text` / `message`）。
//!
//! **只注册 v2**：设计稿与 `core-openapi` 的 v1 都没有 `global/optimize-prompt` 路由，实现不能
//! 单方面新增 v1 入口；将来若登记 v1，在这里补一个 `VERSIONS` 循环即可。
//!
//! 端点映射（对齐设计稿端点表与异常场景表）：
//!
//! | 业务结果 | HTTP | 响应体 |
//! |---|---|---|
//! | `Ok(text)` | 200 | `result: ok`、`text`、无 `message` |
//! | `Err(Api { message: Some })`（小模型失败/空响应） | 200 | `result: error`、无 `text`、`message` |
//! | `Err(OutputTooLong { original })` | 200 | `result: error`、`text: original`（**仅此分支带 text**）、`message: "...exceeds the length limit"` |
//! | `prompt` 缺失/空 | 400 | `ApiError::invalid_request` 信封 |
//! | 其它内部错误 | 500 | `ApiError::internal` 信封 |
//!
//! 错误统一使用 `ApiError` 信封（与 `session_http` 一致）：参数非法 400，内部错误 500。

use std::io;
use std::sync::Arc;

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method};
use context_management_contracts::context::context_prompt_optimize::OptimizeError;
use context_management_contracts::context::service::ContextPromptOptimizeService;
use context_management_contracts::validate_session_id;
use core_contracts::SessionId;
use core_wire::requests::global::GlobalOptimizePromptBody;
use core_wire::responses::global::{OptimizePromptResponse, OptimizePromptResponseResult};

/// 优化端点路径。设计稿只登记 v2（`core-openapi` 的 v1 没有该路由）。
const OPTIMIZE_PROMPT_PATH: &str = "/api/v2/global/optimize-prompt";

/// 超限分支的对外文案（设计稿：「...exceeds length limit...」，仅此分支带 `text`）。
const LENGTH_LIMIT_MESSAGE: &str = "optimized prompt exceeds the length limit";

/// 参数非法的错误码。
const INVALID_REQUEST_CODE: &str = "global.optimize_prompt.invalid_request";

/// 把优化端点注册到当前运行代次的 HTTP 路由上。
pub(super) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    optimize: Arc<ContextPromptOptimizeService>,
) -> io::Result<()> {
    http.register(
        ctx,
        Method::POST,
        OPTIMIZE_PROMPT_PATH,
        move |Json(body): Json<GlobalOptimizePromptBody>| {
            let optimize = Arc::clone(&optimize);
            async move { optimize_prompt(optimize, body).await }
        },
    )
}

/// 优化一个用户草稿提示词：无会话上下文，纯旁路，不写对话历史。
async fn optimize_prompt(
    service: Arc<ContextPromptOptimizeService>,
    body: GlobalOptimizePromptBody,
) -> Result<Json<OptimizePromptResponse>, ApiError> {
    let prompt = body.prompt;
    // 参数非法：`prompt` 缺失由 wire 反序列化拒绝（400），空串/纯空白在这里拒绝。
    if prompt.trim().is_empty() {
        return Err(ApiError::invalid_request(
            INVALID_REQUEST_CODE,
            "prompt must not be empty",
        ));
    }
    let conversation_context = body.conversation_context.as_deref();
    // 可选会话：给出时按该会话解析工作目录与会话模型；格式非法是参数错误。
    let session_id = match body.session_id.as_deref() {
        Some(session_id) => {
            let id = SessionId::from(session_id.to_owned());
            validate_session_id(&id).map_err(|_| {
                ApiError::invalid_request(INVALID_REQUEST_CODE, "invalid session id")
            })?;
            Some(id)
        }
        None => None,
    };
    match service
        .api
        .optimize_prompt(&prompt, conversation_context, session_id.as_ref())
        .await
    {
        Ok(text) => Ok(Json(OptimizePromptResponse {
            result: OptimizePromptResponseResult::Ok,
            text: Some(text),
            message: None,
        })),
        Err(OptimizeError::Api {
            message: Some(message),
        }) => Ok(Json(OptimizePromptResponse {
            result: OptimizePromptResponseResult::Error,
            text: None,
            message: Some(message),
        })),
        // 服务用 `message: None` 表达「调用方参数错误」（空输入）；prompt 已通过非空校验，
        // 走到这里说明服务内部出现了未分类的失败。
        Err(OptimizeError::Api { message: None }) => Err(ApiError::internal(
            "prompt optimization failed without a reason",
        )),
        Err(OptimizeError::OutputTooLong { original }) => Ok(Json(OptimizePromptResponse {
            result: OptimizePromptResponseResult::Error,
            // 超限不截断：`text` 回传原输入，供调用方回退。
            text: Some(original),
            message: Some(LENGTH_LIMIT_MESSAGE.to_owned()),
        })),
    }
}
