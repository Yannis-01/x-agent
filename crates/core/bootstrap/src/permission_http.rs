//! SDK 权限接口的 HTTP 入口：待审批列表、回复审批、审批风险解释，权限规则的查询、新增和删除，
//! 以及会话额外工作目录的添加和删除。
//! 请求和响应都使用 SDK 契约库定义的类型；业务由权限插件和审批插件完成。
use crate::{ErrorResponse, ServerState, validation_response};
use axum::{
    Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::StatusCode,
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
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    ExplainPermission, ListPendingPermissionsQuery, ManagePermissionApproval, PendingPermission,
    PermissionExplainFailure, PermissionExplainOutcome, PermissionRisk, ReplyChoice,
    ReplyPermission,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::{
    ExplainPermissionService, PermissionApprovalService,
};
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

/// 审批插件对外发布的服务。
pub(crate) type ApprovalService = PermissionApprovalService;
/// 权限插件对外发布的规则编辑服务。
pub(crate) type RuleEditor = EditPermissionRulesService;
/// 审批插件对外发布的审批风险解释服务。
pub(crate) type Explainer = ExplainPermissionService;
/// 权限插件对外发布的额外工作目录管理服务。
pub(crate) type DirectoryManager = AdditionalDirectoriesService;

#[cfg(test)]
#[path = "../tests/unit/permission_http/tests.rs"]
mod tests;

/// 待审批列表：`permission.list`，v1 和 v2 的定义相同。
pub(crate) const PENDING_PATHS: [&str; 2] = ["/api/v1/permission", "/api/v2/permission"];
/// 回复审批：`permission.reply`，v1 和 v2 的定义相同。
pub(crate) const REPLY_PATHS: [&str; 2] = [
    "/api/v1/permission/{requestID}/reply",
    "/api/v2/permission/{requestID}/reply",
];
/// 规则的查询、新增和删除：`permission.rules.*`，只在 v2 清单里。
pub(crate) const RULES_PATH: &str = "/api/v2/permission/rules";
/// 额外工作目录的添加和删除：`session.addWorkingDirectory` 与 `session.removeDirectory`，只在 v2 清单里。
pub(crate) const WORKING_DIRECTORY_PATH: &str = "/api/v2/session/{sessionID}/working-directory";
/// 审批风险解释：`permission.explain`，只在 v2 清单里。
pub(crate) const EXPLAIN_PATH: &str = "/api/v2/permission/{requestID}/explain";

/// 经当前代次的服务调用权限接口。登记了 Cordis 上下文时每次都解析当前实例：权限插件会在依赖
/// 变化后重启，挂载时取得的实例随即退役，新的审批请求登记在新的实例里。没有登记上下文时（测试）
/// 直接调用挂载时取得的实例。服务不可用或调用失败时按服务不可用响应。
macro_rules! permission_call {
    ($state:expr, $fallback:expr, $service:ty, |$current:ident| $body:expr) => {
        match $state.permission_context() {
            Some(context) => match context.get::<$service>() {
                Ok(current) => match current
                    .call_async(move |$current, _| async move { $body })
                    .await
                {
                    Ok(result) => result,
                    Err(_) => return unavailable(),
                },
                Err(_) => return unavailable(),
            },
            None => {
                let $current = $fallback.as_ref();
                $body
            }
        }
    };
}

/// 列出全部待审批请求。
pub(crate) async fn list_permissions(
    headers: axum::http::HeaderMap,
    State(state): State<ServerState>,
    query: Result<Query<PermissionListQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return validation_response("invalid permission query", None);
    };
    let Some(service) = state.permission_approval() else {
        return unavailable();
    };
    let result = permission_call!(state, service, ApprovalService, |service| {
        service
            .list_pending_permissions(ListPendingPermissionsQuery {
                directory: query.directory,
                workspace: query.workspace,
            })
            .await
    });
    match result {
        Ok(mut pending) => {
            if let Some(session) = headers.get("x-codeagent-run-session") {
                let Ok(id) = session.to_str() else {
                    return validation_response("invalid permission session", None);
                };
                pending
                    .permissions
                    .retain(|request| request.session_id.as_deref() == Some(id));
            }
            match pending_requests(&pending.permissions) {
                Ok(requests) => Json(requests).into_response(),
                Err(_) => unavailable(),
            }
        }
        Err(error) => request_failed(error.http_status(), &error.to_string()),
    }
}

/// 回复一条审批请求；没有传决策时按拒绝处理。
pub(crate) async fn reply_permission(
    State(state): State<ServerState>,
    path: Result<Path<PermissionReplyPath>, PathRejection>,
    body: Result<Json<PermissionReplyRequest>, JsonRejection>,
) -> Response {
    let Ok(Path(path)) = path else {
        return validation_response("invalid permission request id", None);
    };
    let Ok(Json(body)) = body else {
        return validation_response("invalid permission reply", None);
    };
    let Some(service) = state.permission_approval() else {
        return unavailable();
    };
    let result = permission_call!(state, service, ApprovalService, |service| {
        service
            .reply_permission(ReplyPermission {
                request_id: path.request_id,
                reply: body.reply.map(reply_choice),
                message: body.message,
            })
            .await
    });
    match result {
        Ok(replied) => Json(replied).into_response(),
        Err(error) => request_failed(error.http_status(), &error.to_string()),
    }
}

/// 查询各配置来源里的权限规则。
pub(crate) async fn list_rules(
    State(state): State<ServerState>,
    query: Result<Query<PermissionRulesListQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return validation_response("invalid permission query", None);
    };
    let Some(service) = state.rule_editor() else {
        return unavailable();
    };
    let result = permission_call!(state, service, RuleEditor, |editor| {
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
pub(crate) async fn add_rule(
    State(state): State<ServerState>,
    body: Result<Json<PermissionRuleAddRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return validation_response("invalid permission rule", None);
    };
    let Some(service) = state.rule_editor() else {
        return unavailable();
    };
    let result = permission_call!(state, service, RuleEditor, |editor| {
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
pub(crate) async fn delete_rule(
    State(state): State<ServerState>,
    body: Result<Json<PermissionRuleDeleteRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return validation_response("invalid permission rule", None);
    };
    let Some(service) = state.rule_editor() else {
        return unavailable();
    };
    let result = permission_call!(state, service, RuleEditor, |editor| {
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

/// 向会话添加一个额外工作目录。请求里选择持久化时写入用户级配置文件，
/// 否则只对该会话生效；响应是更新后的目录列表。
pub(crate) async fn add_working_directory(
    State(state): State<ServerState>,
    path: Result<Path<SessionAddWorkingDirectoryPath>, PathRejection>,
    query: Result<Query<SessionAddWorkingDirectoryQuery>, QueryRejection>,
    body: Result<Json<SessionAddWorkingDirectoryBody>, JsonRejection>,
) -> Response {
    let Ok(Path(path)) = path else {
        return validation_response("invalid session id", None);
    };
    let Ok(Query(query)) = query else {
        return validation_response("invalid working directory query", None);
    };
    let Ok(Json(body)) = body else {
        return validation_response("invalid working directory request", None);
    };
    let Some(service) = state.directory_manager() else {
        return unavailable();
    };
    let result = permission_call!(state, service, DirectoryManager, |manager| {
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
pub(crate) async fn remove_working_directory(
    State(state): State<ServerState>,
    path: Result<Path<SessionRemoveDirectoryPath>, PathRejection>,
    query: Result<Query<SessionRemoveDirectoryQuery>, QueryRejection>,
    body: Result<Json<SessionRemoveDirectoryBody>, JsonRejection>,
) -> Response {
    let Ok(Path(path)) = path else {
        return validation_response("invalid session id", None);
    };
    let Ok(Query(query)) = query else {
        return validation_response("invalid working directory query", None);
    };
    let Ok(Json(body)) = body else {
        return validation_response("invalid working directory request", None);
    };
    let Some(service) = state.directory_manager() else {
        return unavailable();
    };
    let result = permission_call!(state, service, DirectoryManager, |manager| {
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

/// 解释一条审批请求的风险；没有生成解释时按 SDK 的定义返回失败结果，而不是 HTTP 错误。
pub(crate) async fn explain_permission(
    State(state): State<ServerState>,
    path: Result<Path<PermissionExplainPath>, PathRejection>,
) -> Response {
    let Ok(Path(path)) = path else {
        return validation_response("invalid permission request id", None);
    };
    let Some(service) = state.permission_explainer() else {
        return unavailable();
    };
    // 解释服务给出没有生成的原因；服务调用本身失败时按内部错误返回，不丢失失败阶段。
    let outcome = permission_call!(state, service, Explainer, |explainer| {
        explainer.explain_permission(&path.request_id).await
    })
    .unwrap_or(PermissionExplainOutcome::Unavailable(
        PermissionExplainFailure::Internal,
    ));
    explain_response(outcome).into_response()
}

/// 把插件的解释结果转成 SDK 定义的响应；没有生成解释时 error 是固定的原因字符串。
pub(crate) fn explain_response(
    outcome: PermissionExplainOutcome,
) -> Json<PermissionExplainResponse> {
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
fn pending_requests(
    pending: &[PendingPermission],
) -> Result<Vec<PermissionRequest>, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(pending)?)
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
