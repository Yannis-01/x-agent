//! 五条团队 REST 路由：列表、模式批量切换、成员关闭/终止与消息投递。
//!
//! 处理器只做三件事：解出宿主鉴别出的调用者身份、把传输 DTO 翻成领域请求、把领域结果翻回
//! 传输 DTO。归属校验、幂等与状态迁移都在端口内部（[`AgentTeam`](agent_coordination_contracts::team::AgentTeam) 的实现），
//! 处理器不复制这些规则。

use std::sync::Arc;

use agent_coordination_contracts::subagent::CallerContext;
use agent_coordination_contracts::team::{
    MemberModeChange, SendMessageRequest, SetMemberModesRequest, TeamSummary,
};
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use context_management_contracts::context::PermissionMode;
use context_management_contracts::permission_mode_name;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::responses::team as wire;
use serde::Deserialize;

use super::{
    Generation, authenticated, coordination_error, error_response, internal, permission_denied,
    read_json, scoped_principal, validation,
};

/// 成员路径参数：`{team_name}/members/{member_name}`。
///
/// 模板段用 `snake_case`（与既有插件路由一致），而 `core-wire` 的路径 DTO 把字段重命名成
/// `teamName`/`memberName`，两者不匹配，因此在插件内本地解构。
#[derive(Debug, Deserialize)]
pub struct MemberPath {
    /// 目标团队名。
    pub team_name: String,
    /// 目标成员名。
    pub member_name: String,
}

/// `team.list`：列出团队摘要。
///
/// 不取查询参数：作用域完全由身份决定——`Launcher` 得到全集，`Device` 被拒（403），
/// 因为设备身份看别的用户的团队属于作用域过宽。
/// 响应是**裸数组**（不是 `{ teams: [...] }`），计数是数字，`memberCount` 不含 leader。
pub async fn list_teams(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    let principal = match authenticated(principal) {
        Ok(principal) => principal,
        Err(error) => return error_response(error),
    };
    if let Err(error) = scoped_scope(&principal) {
        return error_response(error);
    }

    match generation.services().team.list_teams(None).await {
        Ok(summaries) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(
                summaries
                    .into_iter()
                    .map(summary)
                    .collect::<Vec<wire::TeamSummary>>(),
            ),
        )
            .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.set_member_modes`：批量切换成员权限模式（全有或全无）。
pub async fn set_member_modes(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<String>,
    body: Body,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let body = match read_json::<core_wire::requests::team::TeamSetMemberModesBody>(body).await {
        Ok(body) => body,
        Err(error) => return error_response(error),
    };
    let team_name = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };
    let request = SetMemberModesRequest {
        team_name,
        changes: body
            .changes
            .into_iter()
            .map(|change| MemberModeChange {
                member_name: change.member_name,
                // 领域层按 `context-management-contracts` 的规范名（camelCase）比对模式，因此
                // 这里经契约的映射函数取值，不手写第二份字面量。
                mode: permission_mode_name(permission_mode(change.mode)).to_owned(),
            })
            .collect(),
    };

    match generation
        .services()
        .team
        .set_member_modes(&caller, request)
        .await
    {
        Ok(result) => Json(wire::TeamSetMemberModeResponse {
            success: result.success,
            team_name: result.team_name,
            updated_count: f64::from(result.updated_count),
            changes: result
                .changes
                .into_iter()
                .map(|change| wire::TeamSetMemberModeResponseChangesItem {
                    member_name: change.member_name,
                    mode: change.mode,
                })
                .collect(),
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.member.shutdown`：请求一个成员协商关闭。
pub async fn shutdown_member(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<MemberPath>,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let MemberPath {
        team_name,
        member_name,
    } = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };

    match generation
        .services()
        .team
        .shutdown_member(&caller, &team_name, &member_name)
        .await
    {
        Ok(result) => Json(wire::TeamMemberShutdownResponse {
            team_name: result.team_name,
            member_name: result.member_name,
            status: member_status_name(result.status).to_owned(),
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.member.terminate`：强制终止一个成员。
pub async fn terminate_member(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<MemberPath>,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let MemberPath {
        team_name,
        member_name,
    } = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };

    match generation
        .services()
        .team
        .terminate_member(&caller, &team_name, &member_name)
        .await
    {
        Ok(result) => Json(wire::TeamMemberTerminateResponse {
            team_name: result.team_name,
            member_name: result.member_name,
            status: member_status_name(result.status).to_owned(),
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// `team.sendMessage`：给团队里的一个成员投递一条消息。
///
/// 归属校验在端口里（"只有本团队的 leader 或成员可以投递"），处理器用
/// `leader_caller` 铸造宿主侧调用方。
pub async fn send_message(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<String>,
    body: Body,
) -> Response {
    let Some(generation) = generation else {
        return error_response(super::unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let body = match read_json::<core_wire::requests::team::TeamMessageRequest>(body).await {
        Ok(body) => body,
        Err(error) => return error_response(error),
    };
    let team_name = path.0;
    let caller = match leader_caller(&generation, &team_name).await {
        Ok(caller) => caller,
        Err(error) => return error_response(error),
    };
    let request = SendMessageRequest {
        team_name,
        recipient_name: body.recipient_name,
        message: body.message,
        sender_name: body.sender_name,
        caller,
    };

    match generation.services().team.send_message(request).await {
        Ok(result) => Json(wire::TeamMessageResponse {
            success: core_wire::LiteralBool::<true>,
            recipient_name: result.recipient_name,
        })
        .into_response(),
        Err(error) => error_response(coordination_error(error)),
    }
}

/// 从团队档案铸造**宿主侧**的调用方上下文（leader 会话 + leader 代理标识）。
///
/// 四条需要调用方身份的路由都用它：端口的归属校验只认"本团队的 leader 会话"（投递还接受本团队
/// 成员，但宿主不持有成员身份），而 HTTP 处理器手里只有宿主鉴别出的人类身份（启动器或设备），拿不到
/// 团队身份。这里**不**伪造一个空 `CallerContext`——那会绕过归属校验，让任何会话都能改别人的
/// 团队——而是从档案反查 leader：宿主中间件已经完成人类鉴权，REST 是宿主的可信入口，它代表的
/// 就是"这支团队的 leader 会话"。团队不存在时档案读取失败（按 404 返回）；旧档案缺
/// `leader_session` 时返回 500（没有可铸造的身份，也不能猜一个）。
///
/// # 团队名先校验
///
/// 团队名会拼进档案路径，而路径层在发布构建里不拒绝 `..` 与分隔符（只有整目录删除例外，见
/// [`crate::team::TeamPaths`] 的模块文档）。处理器**必须先**用协调器同一个校验拒绝非法名字，
/// 再碰档案：否则 `PUT /api/v2/team/%2E%2E%2F…/…` 这类请求会去读 `teams` 根目录之外的
/// `team.json`（发布构建里变成存在性/解析探测，开发构建里则炸在 `team_dir` 的断言上）。
/// 对调用方而言这是入参错误，所以翻译成 400 `validation`（端口层同样的失败是 `Internal`，
/// 因为契约没有入参错误变体）。
async fn leader_caller(
    generation: &Generation,
    team_name: &str,
) -> Result<CallerContext, core_wire::ErrorResponse> {
    crate::team::validate_team_name(team_name)
        .map_err(|_| validation(crate::team::INVALID_TEAM_NAME))?;
    let manifest = generation
        .services()
        .archive
        .load(team_name)
        .await
        .map_err(coordination_error)?;
    let Some(session_id) = manifest.leader_session else {
        return Err(internal("the team archive has no leader session"));
    };
    Ok(CallerContext {
        session_id,
        agent_id: manifest.leader_id,
        // 代理类型只用于派发链路的定义解析，团队操作不看它。
        agent_type: None,
    })
}

/// `GET /api/v2/team` 的身份作用域：`Device` 身份一律拒绝。
///
/// 该路由不接受会话查询参数，插件没有证据把设备身份收窄到它自己用户的会话；
/// 而"哪些会话属于这个用户"不在本插件的服务面里，宿主中间件才是权威。
fn scoped_scope(principal: &RequestPrincipal) -> Result<(), core_wire::ErrorResponse> {
    match principal {
        RequestPrincipal::Device { .. } => {
            Err(permission_denied("a device request cannot list every team"))
        }
        RequestPrincipal::Launcher => Ok(()),
    }
}

/// 领域摘要 → 传输摘要（计数是数字，`memberCount` 不含 leader）。
fn summary(summary: TeamSummary) -> wire::TeamSummary {
    wire::TeamSummary {
        name: summary.name,
        member_count: f64::from(summary.member_count),
        running_count: f64::from(summary.running_count),
        idle_count: f64::from(summary.idle_count),
    }
}

/// 成员操作后的状态名：与 `core-wire` 的 `status` 字符串同一取值（`snake_case`）。
fn member_status_name(
    status: agent_coordination_contracts::team::MemberOperationStatus,
) -> &'static str {
    use agent_coordination_contracts::team::MemberOperationStatus;
    match status {
        MemberOperationStatus::Running => "running",
        MemberOperationStatus::Idle => "idle",
        MemberOperationStatus::ShutdownRequested => "shutdown_requested",
        MemberOperationStatus::Terminated => "terminated",
    }
}

/// 传输层的模式名 → 会话契约的权限模式。
///
/// 两个枚举的取值一一对应（`core-wire` 的 `changes[].mode` 与 `PermissionMode` 都是同一组
/// camelCase 名称）；不认识的取值不会出现在这里——反序列化已经按枚举拒绝过了。
fn permission_mode(
    mode: core_wire::requests::team::TeamSetMemberModesBodyChangesItemMode,
) -> PermissionMode {
    use core_wire::requests::team::TeamSetMemberModesBodyChangesItemMode as Wire;
    match mode {
        Wire::AcceptEdits => PermissionMode::AcceptEdits,
        Wire::BypassPermissions => PermissionMode::BypassPermissions,
        Wire::Default => PermissionMode::Default,
        Wire::DontAsk => PermissionMode::DontAsk,
        Wire::Plan => PermissionMode::Plan,
        Wire::Auto => PermissionMode::Auto,
    }
}
