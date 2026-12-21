//! SDK 权限接口的 HTTP 边界：待审批列表、回复审批、审批风险解释，权限规则的查询、新增和删除，
//! 以及会话额外工作目录的查询、添加和删除。
//!
//! 请求和响应都使用 SDK 契约库定义的类型；审批业务由本插件完成，规则和工作目录业务由权限
//! 插件发布的服务完成。宿主访问中间件统一鉴别调用者，这里的处理器只读取请求扩展里的身份，
//! 不重复校验令牌或浏览器来源。

use crate::contracts::permission_approval::{
    ExplainPermission, ListPendingPermissionsQuery, ManagePermissionApproval, PendingPermission,
    PermissionExplainFailure, PermissionExplainOutcome, PermissionRisk, ReplyChoice,
    ReplyPermission,
};
use crate::contracts::services::permission_approval::{
    ExplainPermissionService, PermissionApprovalService,
};
use agent_plugin_http::{ApiError, DeclaredRoute, HttpRegistrar, Json, Method, Path, Query};
use axum::{
    extract::Extension,
    handler::Handler,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_permission::contracts::permission::{
    AddAdditionalDirectory, AdditionalDirectory, ManageAdditionalDirectories,
    RemoveAdditionalDirectory,
};
use codeagent_plugin_permission::contracts::permission_rules::{
    AddPermissionRuleRequest, DeletePermissionRuleRequest, EditPermissionRules,
    ListPermissionRulesQuery, PermissionRuleSource, PermissionRuleValue, RuleBehavior,
};
use codeagent_plugin_permission::contracts::services::permission::AdditionalDirectoriesService;
use codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService;
use context_management_contracts::session::{SessionError, service::session::SessionService};
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use core_wire::requests::permission::{
    PermissionExplainPath, PermissionListQuery, PermissionReplyPath, PermissionReplyRequest,
    PermissionReplyRequestReply, PermissionRuleAddRequest, PermissionRuleAddRequestRuleBehavior,
    PermissionRuleAddRequestSource, PermissionRuleDeleteRequest,
    PermissionRuleDeleteRequestRuleBehavior, PermissionRuleDeleteRequestSource,
    PermissionRulesListQuery, PermissionRulesListQueryBehavior,
};
use core_wire::requests::session::{
    SessionAddWorkingDirectoryBody, SessionAddWorkingDirectoryPath,
    SessionAddWorkingDirectoryQuery, SessionRemoveDirectoryBody, SessionRemoveDirectoryPath,
    SessionRemoveDirectoryQuery,
};
use core_wire::responses::permission::{
    PermissionExplainData, PermissionExplainDataRisk, PermissionExplainResponse, PermissionRequest,
    PermissionRuleAddResponse, PermissionRuleItem, PermissionRulesListResponse,
};
use core_wire::responses::session::{WorkingDirectoryList, WorkingDirectoryListDirectoriesItem};
use std::{io, sync::Arc};

/// 权限接口在审批插件未挂载时仍然对外声明，返回与迁移前一致的 503 文字。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/permission",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/permission",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/permission/{requestID}/reply",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/permission/{requestID}/reply",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/permission/{requestID}/explain",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/session/{sessionID}/working-directory",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/session/{sessionID}/working-directory",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/session/{sessionID}/working-directory",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/permission/rules",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/permission/rules",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/permission/rules",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "permission service is unavailable",
    },
];

/// 一个已激活代次的审批服务与 Cordis 上下文，随路由闭包共享。
#[derive(Clone)]
struct HttpState {
    kernel_bridge: Option<Arc<dyn crate::permission_approval::config::KernelApprovalBridge>>,
    approval: Arc<PermissionApprovalService>,
    context: Context,
    /// 解释服务由独立组件发布，不声明为依赖，避免解释组件重建时重启审批并丢失待审批请求。
    root: Context,
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(
            ErrorResponse::new("permission_denied", "Bearer token required", false)
                .with_status(StatusCode::UNAUTHORIZED.as_u16()),
        ),
    )
        .into_response()
}

/// 宿主中间件已经完成令牌和浏览器校验；处理器只要求请求里带有已鉴别的身份。
fn require_principal(principal: Option<RequestPrincipal>) -> Result<(), Response> {
    principal.map(|_| ()).ok_or_else(unauthorized)
}

fn kernel_principal(
    principal: &RequestPrincipal,
) -> crate::permission_approval::config::KernelApprovalPrincipal {
    use crate::permission_approval::config::KernelApprovalPrincipal;
    match principal {
        RequestPrincipal::Launcher => KernelApprovalPrincipal::LocalOperator,
        RequestPrincipal::Device { owner_id } => KernelApprovalPrincipal::User(owner_id.clone()),
    }
}

fn validation(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorResponse::new("validation", message, false)),
    )
        .into_response()
}

/// 经当前代次的服务调用权限接口。规则、工作目录和解释服务由其他组件发布，每次请求都解析
/// 当前实例：这些组件会在依赖变化后重启，挂载时取得的实例随即退役。服务不可用或调用失败时
/// 按服务不可用响应。
macro_rules! permission_call {
    ($context:expr, $service:ty, |$current:ident| $body:expr) => {
        match $context.get::<$service>() {
            Ok(current) => match current
                .call_async(move |$current, _| async move { $body })
                .await
            {
                Ok(result) => result,
                Err(_) => return unavailable(),
            },
            Err(_) => return unavailable(),
        }
    };
}

impl HttpState {
    // 独立装配权限插件时可以没有会话服务。完整宿主应先检查会话，再读写目录配置。
    fn check_directory_session(&self, id: &str) -> Result<(), Response> {
        let Ok(sessions) = self.context.get::<SessionService>() else {
            return Ok(());
        };
        let id = SessionId::from(id.to_owned());
        match sessions.call(|service, _| service.api.get_cwd(&id)) {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(SessionError::NotFound)) => {
                Err(ApiError::not_found("session.not_found", "Session not found").into_response())
            }
            _ => Err(unavailable()),
        }
    }

    /// 列出全部待审批请求。
    async fn list(
        &self,
        principal: Option<RequestPrincipal>,
        headers: HeaderMap,
        query: Result<Query<PermissionListQuery>, Response>,
    ) -> Response {
        let Some(principal) = principal else {
            return unauthorized();
        };
        let Query(query) = match query {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Ok(session) = headers
            .get("x-codeagent-run-session")
            .map(|h| h.to_str())
            .transpose()
        else {
            return validation("invalid permission session");
        };
        let session = query
            .session_id
            .clone()
            .or_else(|| session.map(str::to_owned));
        let directory = match query.directory.as_deref() {
            Some(value) => match normalize_directory(value) {
                Ok(path) => Some(path),
                Err(_) => return validation("invalid permission directory"),
            },
            None => None,
        };
        match self
            .approval
            .list_pending_permissions(ListPendingPermissionsQuery {
                directory: directory.map(|path| path.to_string_lossy().into_owned()),
                workspace: query.workspace,
                session,
            })
            .await
        {
            Ok(mut pending) => {
                if let Some(bridge) = &self.kernel_bridge {
                    match bridge.pending(kernel_principal(&principal)).await {
                        Ok(kernel) => pending.permissions.extend(kernel),
                        Err(error) => {
                            return request_failed(error.http_status(), &error.to_string());
                        }
                    }
                }
                match pending_requests(&pending.permissions, None) {
                    Ok(requests) => Json(requests).into_response(),
                    Err(_) => unavailable(),
                }
            }
            Err(error) => request_failed(error.http_status(), &error.to_string()),
        }
    }

    /// 回复一条审批请求；没有传决策时按拒绝处理。
    async fn reply(
        &self,
        principal: Option<RequestPrincipal>,
        path: Result<Path<PermissionReplyPath>, Response>,
        body: Result<Json<PermissionReplyRequest>, Response>,
    ) -> Response {
        let Some(principal) = principal else {
            return unauthorized();
        };
        let Path(path) = match path {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Json(body) = match body {
            Ok(value) => value,
            Err(response) => return response,
        };
        let request = ReplyPermission {
            request_id: path.request_id.clone(),
            reply: body.reply.map(reply_choice),
            message: body.message.clone(),
        };
        if let Some(bridge) = &self.kernel_bridge {
            match bridge
                .reply(kernel_principal(&principal), request.clone())
                .await
            {
                Ok(Some(replied)) => return Json(replied).into_response(),
                Ok(None) => {}
                Err(error) => return request_failed(error.http_status(), &error.to_string()),
            }
        }
        match self.approval.reply_permission(request).await {
            Ok(replied) => Json(replied).into_response(),
            Err(error) => request_failed(error.http_status(), &error.to_string()),
        }
    }

    /// 查询各配置来源里的权限规则。
    async fn list_rules(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<PermissionRulesListQuery>, Response>,
    ) -> Response {
        if let Err(response) = require_principal(principal) {
            return response;
        }
        let Query(query) = match query {
            Ok(value) => value,
            Err(response) => return response,
        };
        let result = permission_call!(self.context, EditPermissionRulesService, |editor| {
            editor
                .list_permission_rules(ListPermissionRulesQuery {
                    behavior: query.behavior.map(listed_behavior),
                    directory: query.directory,
                    workspace: query.workspace,
                    // SDK HTTP 接口不提供会话规则：会话规则只供插件之间调用。
                    session_id: None,
                })
                .await
        });
        match result {
            Ok(rules) => match rule_items(&rules) {
                Ok(rules) => Json(PermissionRulesListResponse { rules }).into_response(),
                Err(_) => unavailable(),
            },
            Err(error) => request_failed(error.http_status(), &error.to_string()),
        }
    }

    /// 向可编辑的配置来源追加一条规则，并让内存里的规则立即生效。
    async fn add_rule(
        &self,
        principal: Option<RequestPrincipal>,
        body: Result<Json<PermissionRuleAddRequest>, Response>,
    ) -> Response {
        if let Err(response) = require_principal(principal) {
            return response;
        }
        let Json(body) = match body {
            Ok(value) => value,
            Err(response) => return response,
        };
        let result = permission_call!(self.context, EditPermissionRulesService, |editor| {
            editor
                .add_permission_rule(AddPermissionRuleRequest {
                    source: added_source(body.source),
                    behavior: rule_behavior(body.rule_behavior),
                    rule_value: PermissionRuleValue {
                        tool_name: body.rule_value.tool_name,
                        rule_content: body.rule_value.rule_content,
                    },
                    directory: body.directory,
                    workspace: body.workspace,
                    // SDK HTTP 接口不提供会话规则：会话规则只供插件之间调用。
                    session_id: None,
                })
                .await
        });
        match result {
            Ok(receipt) => match rule_item(&receipt.rule) {
                Ok(rule) => Json(PermissionRuleAddResponse {
                    success: receipt.success,
                    rule,
                })
                .into_response(),
                Err(_) => unavailable(),
            },
            Err(error) => request_failed(error.http_status(), &error.to_string()),
        }
    }

    /// 按原始字符串从配置来源里删除一条规则。
    async fn delete_rule(
        &self,
        principal: Option<RequestPrincipal>,
        body: Result<Json<PermissionRuleDeleteRequest>, Response>,
    ) -> Response {
        if let Err(response) = require_principal(principal) {
            return response;
        }
        let Json(body) = match body {
            Ok(value) => value,
            Err(response) => return response,
        };
        let result = permission_call!(self.context, EditPermissionRulesService, |editor| {
            editor
                .delete_permission_rule(DeletePermissionRuleRequest {
                    source: deleted_source(body.source),
                    behavior: deleted_behavior(body.rule_behavior),
                    raw_rule_string: body.raw_rule_string,
                    directory: body.directory,
                    workspace: body.workspace,
                    // SDK HTTP 接口不提供会话规则：会话规则只供插件之间调用。
                    session_id: None,
                })
                .await
        });
        match result {
            Ok(deleted) => Json(deleted).into_response(),
            Err(error) => request_failed(error.http_status(), &error.to_string()),
        }
    }

    /// 列出会话当前生效的额外工作目录：会话级目录在前，其后是各层配置里的目录。
    async fn list_working_directories(
        &self,
        principal: Option<RequestPrincipal>,
        path: Result<Path<SessionAddWorkingDirectoryPath>, Response>,
        query: Result<Query<SessionAddWorkingDirectoryQuery>, Response>,
    ) -> Response {
        if let Err(response) = require_principal(principal) {
            return response;
        }
        let Path(path) = match path {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Query(query) = match query {
            Ok(value) => value,
            Err(response) => return response,
        };
        let result = permission_call!(self.context, AdditionalDirectoriesService, |manager| {
            manager
                .list_additional_directories(
                    &path.session_id,
                    query.directory.as_deref().map(std::path::Path::new),
                )
                .await
        });
        working_directory_response(result)
    }

    /// 向会话添加一个额外工作目录。请求里选择持久化时写入用户级配置文件，
    /// 否则只对该会话生效；响应是更新后的目录列表。
    async fn add_working_directory(
        &self,
        principal: Option<RequestPrincipal>,
        path: Result<Path<SessionAddWorkingDirectoryPath>, Response>,
        query: Result<Query<SessionAddWorkingDirectoryQuery>, Response>,
        body: Result<Json<SessionAddWorkingDirectoryBody>, Response>,
    ) -> Response {
        if let Err(response) = require_principal(principal) {
            return response;
        }
        let Path(path) = match path {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Query(query) = match query {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Json(body) = match body {
            Ok(value) => value,
            Err(response) => return response,
        };
        if let Err(response) = self.check_directory_session(&path.session_id) {
            return response;
        }
        let result = permission_call!(self.context, AdditionalDirectoriesService, |manager| {
            manager
                .add_additional_directory(AddAdditionalDirectory {
                    session_id: path.session_id.clone(),
                    path: body.path.clone().into(),
                    persist: body.persist.unwrap_or(false),
                    directory: query.directory.map(std::path::PathBuf::from),
                })
                .await
        });
        working_directory_response(result)
    }

    /// 从会话删除一个额外工作目录，响应是更新后的目录列表。
    /// 请求里的持久化标记决定是否改动配置文件：不带或为假时只对该会话移除，配置文件不变；
    /// 为真时同时把用户级配置里的这个目录从配置文件里移除。
    async fn remove_working_directory(
        &self,
        principal: Option<RequestPrincipal>,
        path: Result<Path<SessionRemoveDirectoryPath>, Response>,
        query: Result<Query<SessionRemoveDirectoryQuery>, Response>,
        body: Result<Json<SessionRemoveDirectoryBody>, Response>,
    ) -> Response {
        if let Err(response) = require_principal(principal) {
            return response;
        }
        let Path(path) = match path {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Query(query) = match query {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Json(body) = match body {
            Ok(value) => value,
            Err(response) => return response,
        };
        if let Err(response) = self.check_directory_session(&path.session_id) {
            return response;
        }
        let result = permission_call!(self.context, AdditionalDirectoriesService, |manager| {
            manager
                .remove_additional_directory(RemoveAdditionalDirectory {
                    session_id: path.session_id.clone(),
                    path: body.path.clone().into(),
                    persist: body.persist.unwrap_or(false),
                    directory: query.directory.map(std::path::PathBuf::from),
                })
                .await
        });
        working_directory_response(result)
    }

    /// 解释一条审批请求的风险；没有生成解释时按 SDK 的定义返回失败结果，而不是 HTTP 错误。
    async fn explain(
        &self,
        principal: Option<RequestPrincipal>,
        path: Result<Path<PermissionExplainPath>, Response>,
    ) -> Response {
        if let Err(response) = require_principal(principal) {
            return response;
        }
        let Path(path) = match path {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Ok(explainer) = self.root.get::<ExplainPermissionService>() else {
            return unavailable();
        };
        let request_id = path.request_id;
        // 解释服务给出没有生成的原因；服务调用本身失败时按内部错误返回，不丢失失败阶段。
        let outcome = match explainer
            .call_async(
                |explainer, _| async move { explainer.explain_permission(&request_id).await },
            )
            .await
        {
            Ok(outcome) => outcome.unwrap_or(PermissionExplainOutcome::Unavailable(
                PermissionExplainFailure::Internal,
            )),
            Err(_) => return unavailable(),
        };
        explain_response(outcome).into_response()
    }
}

/// 把目录管理的结果转成响应：成功时给出更新后的目录列表，失败时按错误的状态码返回。
fn working_directory_response(
    result: Result<
        Vec<AdditionalDirectory>,
        codeagent_plugin_permission::contracts::permission::PermissionError,
    >,
) -> Response {
    match result {
        Ok(directories) => Json(working_directory_list(&directories)).into_response(),
        Err(error) => request_failed(error.http_status(), &error.to_string()),
    }
}

/// 把插件的目录列表转成 SDK 定义的形状，每个目录带上来源。
fn working_directory_list(directories: &[AdditionalDirectory]) -> WorkingDirectoryList {
    WorkingDirectoryList {
        directories: directories
            .iter()
            .map(|directory| WorkingDirectoryListDirectoriesItem {
                path: directory.path.to_string_lossy().into_owned(),
                source: Some(directory.source.name().to_owned()),
            })
            .collect(),
    }
}

/// 把插件的解释结果转成 SDK 定义的响应；没有生成解释时 error 是固定的原因字符串。
fn explain_response(outcome: PermissionExplainOutcome) -> Json<PermissionExplainResponse> {
    let outcome = match outcome {
        PermissionExplainOutcome::Generated(explanation) => explanation,
        PermissionExplainOutcome::Unavailable(failure) => {
            return Json(PermissionExplainResponse {
                success: false,
                explanation: None,
                error: Some(failure.code().to_owned()),
            });
        }
    };
    let risk = match outcome.risk {
        PermissionRisk::Low => PermissionExplainDataRisk::Low,
        PermissionRisk::Medium => PermissionExplainDataRisk::Medium,
        PermissionRisk::High => PermissionExplainDataRisk::High,
    };
    Json(PermissionExplainResponse {
        success: true,
        explanation: Some(PermissionExplainData {
            text: outcome.text,
            risk,
            risk_desc: outcome.risk_desc,
        }),
        error: None,
    })
}

// 插件的出参和 SDK 的类型字段相同，转换时经过 JSON，保证返回的内容符合 SDK 的定义。
/// 把接口入参的目录规范化为绝对路径；空串和无法解析的路径返回错误。
fn normalize_directory(value: &str) -> Result<std::path::PathBuf, ()> {
    let path = std::path::Path::new(value);
    if path.as_os_str().is_empty() {
        return Err(());
    }
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|base| base.join(path))
        .map_err(|_| ())
}

/// 把插件的待审批记录转成 SDK 响应的 JSON 值。`extras` 与
/// `permission-approval/request.asked` 事件携带的内容一致；其余字段先按 SDK 类型校验，
/// 再把 `extras` 合并回最终载荷，这样 SDK 契约尚未发布 `extras` 字段时列表也不会丢掉它。
fn pending_requests(
    pending: &[PendingPermission],
    session: Option<&str>,
) -> Result<Vec<serde_json::Value>, serde_json::Error> {
    let visible: Vec<_> = pending
        .iter()
        .filter(|item| session.is_none_or(|s| item.session_id.as_deref() == Some(s)))
        .collect();
    let values: Vec<serde_json::Value> = serde_json::from_value(serde_json::to_value(&visible)?)?;
    let mut requests = Vec::with_capacity(values.len());
    for value in values {
        let extras = value.get("extras").cloned().filter(|v| v.is_object());
        let mut object = match value {
            serde_json::Value::Object(map) => map,
            _ => unreachable!("pending permission serializes to an object"),
        };
        object.remove("extras");
        let request: PermissionRequest = serde_json::from_value(serde_json::Value::Object(object))?;
        let mut json = serde_json::to_value(&request)?;
        if let (Some(extras), Some(target)) = (extras, json.as_object_mut()) {
            target.insert("extras".into(), extras);
        }
        requests.push(json);
    }
    Ok(requests)
}

fn rule_items(
    rules: &[codeagent_plugin_permission::contracts::permission_rules::PermissionRuleItem],
) -> Result<Vec<PermissionRuleItem>, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(rules)?)
}

fn rule_item(
    rule: &codeagent_plugin_permission::contracts::permission_rules::PermissionRuleItem,
) -> Result<PermissionRuleItem, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(rule)?)
}

fn reply_choice(reply: PermissionReplyRequestReply) -> ReplyChoice {
    match reply {
        PermissionReplyRequestReply::Once => ReplyChoice::Once,
        PermissionReplyRequestReply::Always => ReplyChoice::Always,
        PermissionReplyRequestReply::Reject => ReplyChoice::Reject,
    }
}

fn rule_behavior(behavior: PermissionRuleAddRequestRuleBehavior) -> RuleBehavior {
    match behavior {
        PermissionRuleAddRequestRuleBehavior::Allow => RuleBehavior::Allow,
        PermissionRuleAddRequestRuleBehavior::Deny => RuleBehavior::Deny,
        PermissionRuleAddRequestRuleBehavior::Ask => RuleBehavior::Ask,
    }
}

fn deleted_behavior(behavior: PermissionRuleDeleteRequestRuleBehavior) -> RuleBehavior {
    match behavior {
        PermissionRuleDeleteRequestRuleBehavior::Allow => RuleBehavior::Allow,
        PermissionRuleDeleteRequestRuleBehavior::Deny => RuleBehavior::Deny,
        PermissionRuleDeleteRequestRuleBehavior::Ask => RuleBehavior::Ask,
    }
}

fn listed_behavior(behavior: PermissionRulesListQueryBehavior) -> RuleBehavior {
    match behavior {
        PermissionRulesListQueryBehavior::Allow => RuleBehavior::Allow,
        PermissionRulesListQueryBehavior::Deny => RuleBehavior::Deny,
        PermissionRulesListQueryBehavior::Ask => RuleBehavior::Ask,
    }
}

fn added_source(source: PermissionRuleAddRequestSource) -> PermissionRuleSource {
    match source {
        PermissionRuleAddRequestSource::UserSettings => PermissionRuleSource::UserSettings,
        PermissionRuleAddRequestSource::AdditionalSettings => {
            PermissionRuleSource::AdditionalSettings
        }
        PermissionRuleAddRequestSource::ProjectSettings => PermissionRuleSource::ProjectSettings,
        PermissionRuleAddRequestSource::LocalSettings => PermissionRuleSource::LocalSettings,
    }
}

fn deleted_source(source: PermissionRuleDeleteRequestSource) -> PermissionRuleSource {
    match source {
        PermissionRuleDeleteRequestSource::UserSettings => PermissionRuleSource::UserSettings,
        PermissionRuleDeleteRequestSource::AdditionalSettings => {
            PermissionRuleSource::AdditionalSettings
        }
        PermissionRuleDeleteRequestSource::ProjectSettings => PermissionRuleSource::ProjectSettings,
        PermissionRuleDeleteRequestSource::LocalSettings => PermissionRuleSource::LocalSettings,
    }
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "permission.unavailable",
            "permission service is unavailable",
            true,
        )),
    )
        .into_response()
}

fn request_failed(status: u16, detail: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let code = if status.is_client_error() {
        "permission.invalid_request"
    } else {
        "permission.request_failed"
    };
    (
        status,
        Json(
            ErrorResponse::new(code, detail, status.is_server_error()).with_status(status.as_u16()),
        ),
    )
        .into_response()
}

/// 为当前代次登记全部权限接口路由。任何一条登记失败都会阻止插件激活。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    approval: Arc<PermissionApprovalService>,
    context: Context,
    kernel_bridge: Option<Arc<dyn crate::permission_approval::config::KernelApprovalBridge>>,
) -> io::Result<()> {
    let root = context.root();
    let state = HttpState {
        kernel_bridge,
        approval,
        context,
        root,
    };

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v1/permission",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              query: Result<Query<PermissionListQuery>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .list(
                        principal.map(|Extension(principal)| principal),
                        headers,
                        query,
                    )
                    .await
            }
        },
    )?;

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/permission",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              query: Result<Query<PermissionListQuery>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .list(
                        principal.map(|Extension(principal)| principal),
                        headers,
                        query,
                    )
                    .await
            }
        },
    )?;

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v1/permission/{requestID}/reply",
        move |principal: Option<Extension<RequestPrincipal>>,
              path: Result<Path<PermissionReplyPath>, Response>,
              body: Result<Json<PermissionReplyRequest>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .reply(principal.map(|Extension(principal)| principal), path, body)
                    .await
            }
        },
    )?;

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/permission/{requestID}/reply",
        move |principal: Option<Extension<RequestPrincipal>>,
              path: Result<Path<PermissionReplyPath>, Response>,
              body: Result<Json<PermissionReplyRequest>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .reply(principal.map(|Extension(principal)| principal), path, body)
                    .await
            }
        },
    )?;

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/permission/{requestID}/explain",
        move |principal: Option<Extension<RequestPrincipal>>,
              path: Result<Path<PermissionExplainPath>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .explain(principal.map(|Extension(principal)| principal), path)
                    .await
            }
        },
    )?;

    let permission = state.clone();
    let list_directory =
        move |principal: Option<Extension<RequestPrincipal>>,
              path: Result<Path<SessionAddWorkingDirectoryPath>, Response>,
              query: Result<Query<SessionAddWorkingDirectoryQuery>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .list_working_directories(
                        principal.map(|Extension(principal)| principal),
                        path,
                        query,
                    )
                    .await
            }
        };
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/session/{sessionID}/working-directory",
        list_directory,
    )?;

    let permission = state.clone();
    let add_directory =
        move |principal: Option<Extension<RequestPrincipal>>,
              path: Result<Path<SessionAddWorkingDirectoryPath>, Response>,
              query: Result<Query<SessionAddWorkingDirectoryQuery>, Response>,
              body: Result<Json<SessionAddWorkingDirectoryBody>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .add_working_directory(
                        principal.map(|Extension(principal)| principal),
                        path,
                        query,
                        body,
                    )
                    .await
            }
        };
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/session/{sessionID}/working-directory",
        add_directory.layer(axum::extract::DefaultBodyLimit::max(4096)),
    )?;

    let permission = state.clone();
    let remove_directory =
        move |principal: Option<Extension<RequestPrincipal>>,
              path: Result<Path<SessionRemoveDirectoryPath>, Response>,
              query: Result<Query<SessionRemoveDirectoryQuery>, Response>,
              body: Result<Json<SessionRemoveDirectoryBody>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .remove_working_directory(
                        principal.map(|Extension(principal)| principal),
                        path,
                        query,
                        body,
                    )
                    .await
            }
        };
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v2/session/{sessionID}/working-directory",
        remove_directory.layer(axum::extract::DefaultBodyLimit::max(4096)),
    )?;

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/permission/rules",
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Result<Query<PermissionRulesListQuery>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .list_rules(principal.map(|Extension(principal)| principal), query)
                    .await
            }
        },
    )?;

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/permission/rules",
        move |principal: Option<Extension<RequestPrincipal>>,
              body: Result<Json<PermissionRuleAddRequest>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .add_rule(principal.map(|Extension(principal)| principal), body)
                    .await
            }
        },
    )?;

    let permission = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v2/permission/rules",
        move |principal: Option<Extension<RequestPrincipal>>,
              body: Result<Json<PermissionRuleDeleteRequest>, Response>| {
            let permission = permission.clone();
            async move {
                permission
                    .delete_rule(principal.map(|Extension(principal)| principal), body)
                    .await
            }
        },
    )?;

    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/http/tests.rs"]
mod tests;
