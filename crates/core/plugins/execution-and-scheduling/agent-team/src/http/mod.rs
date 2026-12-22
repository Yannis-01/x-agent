//! 团队插件的五条 REST 路由。
//!
//! 路由在装配期经 `HttpServerService::registrar_for` 挂到本代次上：每次注册把一份
//! [`Generation`] 的 `Arc` 捕获进处理器闭包，处理器先 [`Generation::active`]，代次退役后一律
//! `503`，绝不再碰已经释放的服务。撤销由 HTTP 服务器按代次负责（与 `session-controller`
//! 同一写法，不需要额外注销）。
//!
//! # 路由表
//!
//! | Contract id | Method | Path | 端口 |
//! |---|---|---|---|
//! | `team.list` | GET | [`TEAM_LIST_PATH`] | [`AgentTeam::list_teams`] |
//! | `team.set_member_modes` | PUT | [`TEAM_SET_MEMBER_MODES_PATH`] | `set_member_modes` |
//! | `team.member.shutdown` | POST | [`TEAM_MEMBER_SHUTDOWN_PATH`] | `shutdown_member` |
//! | `team.member.terminate` | DELETE | [`TEAM_MEMBER_TERMINATE_PATH`] | `terminate_member` |
//! | `team.sendMessage` | POST | [`TEAM_SEND_MESSAGE_PATH`] | `send_message`（caller 由档案里的 leader 铸造） |
//!
//! # 信封与鉴权
//!
//! 成功响应是 `core-wire` 的传输 DTO（`GET /api/v2/team` 是**裸数组**，计数是数字，
//! `memberCount` 不含 leader）；失败一律 [`ApiError`] 信封
//! （`{"error":{"code","error_code","message","details"}}`）：`code` 是 SDK 错误类别，
//! `error_code` 是 `team.*` 稳定原因，`details.cause` 继续带团队层的稳定错误码。
//!
//! 鉴权由宿主访问中间件完成（令牌与 CSRF 都在那里），处理器只读 [`RequestPrincipal`]：
//! `Extension<RequestPrincipal>` 缺席是 401。团队资源的归属校验沿用端口内部规则，处理器只补
//! 作用域规则：插件拿不到"这个团队属于哪个用户"的证据，无法替设备身份收窄范围，因此
//! 五条路由上的 `Device` 一律 403（见 [`scoped_principal`]）。
//!
//! 拆分备注（2026-12-16）：两条子代理恢复 REST 归 `subagent` 插件。
//!
//! 参数提取（`Path`/`Query`）由 axum 在进入处理器之前完成，因此"路径或查询串本身不合法"会先于
//! 缺少身份被拒绝；这与既有插件路由同一口径。

pub mod team;

use agent_plugin_http::{ApiError, ApiErrorCode, Path, StatusCode};
use core_wire::requests::team::{
    TeamMemberShutdownPath, TeamMemberTerminatePath, TeamSendMessagePath, TeamSetMemberModesPath,
};
use std::sync::Arc;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::AgentTeam;
use axum::body::Body;
use axum::extract::Extension;
use cordis_plugin_sdk::{GenerationCancellation, PluginRunContext};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::team::TeamArchive;

/// `GET /api/v2/team` 的 HTTP 路径（`team.list`）。
pub const TEAM_LIST_PATH: &str = "/api/v2/team";
/// `PUT /api/v2/team/{teamName}/members/modes` 的 HTTP 路径（`team.set_member_modes`）。
pub const TEAM_SET_MEMBER_MODES_PATH: &str = "/api/v2/team/{teamName}/members/modes";
/// `POST /api/v2/team/{teamName}/members/{memberName}/shutdown` 的 HTTP 路径
/// （`team.member.shutdown`）。
pub const TEAM_MEMBER_SHUTDOWN_PATH: &str = "/api/v2/team/{teamName}/members/{memberName}/shutdown";
/// `DELETE /api/v2/team/{teamName}/members/{memberName}` 的 HTTP 路径
/// （`team.member.terminate`）。
pub const TEAM_MEMBER_TERMINATE_PATH: &str = "/api/v2/team/{teamName}/members/{memberName}";
/// `POST /api/v2/team/{teamName}/messages` 的 HTTP 路径（`team.sendMessage`）。
pub const TEAM_SEND_MESSAGE_PATH: &str = "/api/v2/team/{teamName}/messages";

/// 一次装配请求体读取的字节上限，与既有插件路由的限额一致。
const MAX_BODY_BYTES: usize = 64 * 1024;

/// 五条路由共用的处理依赖。
///
/// 装配方在 `apply` 里把本代次的端口与档案交进来一次；[`Generation`] 持有它的克隆，处理器
/// 因此不需要全局状态。`archive` 给四条需要调用方身份的路由用：它们从团队档案反查 leader 身份
/// 来铸造 `CallerContext`（见 `team::leader_caller`）。
#[derive(Clone)]
pub struct HttpServices {
    /// 团队端口：列表、模式批量切换、成员关闭/终止与消息投递。
    pub team: Arc<dyn AgentTeam>,
    /// 团队档案：四条需要调用方身份的路由从它反查 leader 会话与 leader 代理标识。
    pub archive: Arc<dyn TeamArchive>,
}

/// 一次插件代次持有的处理依赖与存活信号。
///
/// 处理器不能携带状态，所以在注册路由时把本代次的一份引用绑定进闭包。代次退役后 Cordis 撤销
/// 路由；在撤销完成前到达的请求由 [`Generation::active`] 拦下，不再访问已释放的服务。
pub struct Generation {
    /// 本代次的处理依赖。
    services: HttpServices,
    /// 代次的存活信号。
    cancellation: GenerationCancellation,
}

impl Generation {
    /// 用本次代次已解析的依赖与存活信号构造句柄。
    pub fn new(services: HttpServices, cancellation: GenerationCancellation) -> Self {
        Self {
            services,
            cancellation,
        }
    }

    /// 代次仍然有效时返回自身；已退役时返回 `None`（处理器据此回答 503）。
    pub fn active(self: Arc<Self>) -> Option<Arc<Self>> {
        (!self.cancellation.is_cancelled()).then_some(self)
    }

    /// 本代次的处理依赖。
    pub(crate) fn services(&self) -> &HttpServices {
        &self.services
    }
}

/// 把五条路由注册到本次装配的 HTTP 服务器代次上。
///
/// 依赖 [`HttpServerService`]：它缺席时装配已经失败（`inject` 声明为必需），这里只把解析失败
/// 翻成 [`std::io::Error`]。处理器闭包各自捕获一份 [`Generation`] 的 `Arc`，注册顺序与模块文档
/// 的路由表一致。
pub fn register(ctx: &PluginRunContext, services: &HttpServices) -> std::io::Result<()> {
    let server = ctx
        .service_snapshot::<HttpServerService>()
        .map_err(std::io::Error::other)?;
    let registrar = server.registrar_for(ctx)?;
    let generation = Arc::new(Generation::new(services.clone(), ctx.cancellation()));

    registrar.register(ctx, agent_plugin_http::Method::GET, TEAM_LIST_PATH, {
        let generation = Arc::clone(&generation);
        move |principal: Option<Extension<RequestPrincipal>>| {
            let generation = Arc::clone(&generation);
            async move { team::list_teams(generation.active(), principal).await }
        }
    })?;
    registrar.register(
        ctx,
        agent_plugin_http::Method::PUT,
        TEAM_SET_MEMBER_MODES_PATH,
        {
            let generation = Arc::clone(&generation);
            move |principal: Option<Extension<RequestPrincipal>>,
                  path: Path<TeamSetMemberModesPath>,
                  body: Body| {
                let generation = Arc::clone(&generation);
                async move { team::set_member_modes(generation.active(), principal, path, body).await }
            }
        },
    )?;
    registrar.register(
        ctx,
        agent_plugin_http::Method::POST,
        TEAM_MEMBER_SHUTDOWN_PATH,
        {
            let generation = Arc::clone(&generation);
            move |principal: Option<Extension<RequestPrincipal>>,
                  path: Path<TeamMemberShutdownPath>| {
                let generation = Arc::clone(&generation);
                async move { team::shutdown_member(generation.active(), principal, path).await }
            }
        },
    )?;
    registrar.register(
        ctx,
        agent_plugin_http::Method::DELETE,
        TEAM_MEMBER_TERMINATE_PATH,
        {
            let generation = Arc::clone(&generation);
            move |principal: Option<Extension<RequestPrincipal>>,
                  path: Path<TeamMemberTerminatePath>| {
                let generation = Arc::clone(&generation);
                async move { team::terminate_member(generation.active(), principal, path).await }
            }
        },
    )?;
    registrar.register(
        ctx,
        agent_plugin_http::Method::POST,
        TEAM_SEND_MESSAGE_PATH,
        {
            let generation = Arc::clone(&generation);
            move |principal: Option<Extension<RequestPrincipal>>,
                  path: Path<TeamSendMessagePath>,
                  body: Body| {
                let generation = Arc::clone(&generation);
                async move { team::send_message(generation.active(), principal, path, body).await }
            }
        },
    )?;
    Ok(())
}

/// 宿主鉴别出的调用者身份；缺席是 401。
pub(crate) fn authenticated(
    principal: Option<Extension<RequestPrincipal>>,
) -> Result<RequestPrincipal, ApiError> {
    principal
        .map(|Extension(principal)| principal)
        .ok_or_else(unauthenticated)
}

/// 无法按会话定域的路由共用的身份守卫：`Device` 身份一律 403。
///
/// 插件的归属校验不认识团队名或父会话标识：插件拿不到"这个团队/父会话属于哪个用户"的证据，
/// 因此不能替设备身份收窄范围。让一台已配对设备越过它自己的会话去动别人的团队，
/// 正是本守卫要拦的事情。
///
/// `GET /api/v2/team` **不**走这里：该路由不接受会话查询参数，设备身份一律 403
/// （见 [`team::scoped_scope`]）。
pub(crate) fn scoped_principal(
    principal: Option<Extension<RequestPrincipal>>,
) -> Result<RequestPrincipal, ApiError> {
    match authenticated(principal)? {
        RequestPrincipal::Device { .. } => Err(permission_denied(
            "a device request cannot be scoped to the device's sessions on this route",
        )),
        launcher @ RequestPrincipal::Launcher => Ok(launcher),
    }
}

/// 请求未携带宿主鉴别出的调用者身份。
pub(crate) fn unauthenticated() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Bearer token required",
    )
    .expect("401 allows the unauthorized category")
    .with_error_code("team.unauthorized")
}

/// 调用者身份不允许这个作用域（例如设备身份不带会话）。
pub(crate) fn permission_denied(detail: &str) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden, detail)
        .expect("403 allows the forbidden category")
        .with_error_code("team.permission_denied")
}

/// 请求本身不合法（入参、路径参数或请求体）。
pub(crate) fn validation(detail: &str) -> ApiError {
    ApiError::invalid_request("team.invalid_request", detail)
}

/// 所属代次已经退役：不再访问已释放的服务。
pub(crate) fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::ServiceUnavailable,
        "the team routes are not serving",
    )
    .expect("503 allows service_unavailable")
    .with_error_code("team.unavailable")
}

/// 团队层内部状态不符预期。
pub(crate) fn internal(detail: &str) -> ApiError {
    ApiError::internal(detail).with_error_code("team.server_error")
}

/// 把团队层的结构化错误翻译成传输错误信封。
///
/// `message` 是**固定文案**，因为上游原文可能带本机绝对路径（见 `crate::error` 的模块规则），
/// 跨出进程的地方只留稳定错误码——这里把领域码放进 `details.cause`，诊断仍然看得到"到底是
/// 哪个变体"。
pub(crate) fn coordination_error(error: AgentTeamError) -> ApiError {
    use AgentTeamError as Error;
    let (status, category, code, detail) = match &error {
        // 入参或请求形状不被接受：调用方改入参就能成功。
        Error::MissingField { .. }
        | Error::InvalidMode { .. }
        | Error::UnsupportedRuntime { .. } => (
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidRequest,
            "team.invalid_request",
            "the request is not acceptable",
        ),
        // 目标对象不存在。（`ArchiveCorrupt` **不**在这里：档案存在但读不懂是服务端故障，
        // 不是"对象不存在"，归到下面的 internal——否则损坏的档案会被报成 404。）
        Error::TeamNotFound { .. } | Error::MemberNotFound { .. } => (
            StatusCode::NOT_FOUND,
            ApiErrorCode::NotFound,
            "team.not_found",
            "the requested resource was not found",
        ),
        // 目标存在但调用方不是它的所有者，或能力被关闭。
        Error::NotOwner { .. } | Error::FeatureDisabled => (
            StatusCode::FORBIDDEN,
            ApiErrorCode::Forbidden,
            "team.permission_denied",
            "the caller may not perform this operation",
        ),
        // 本宿主暂时提供不了：换时机或换宿主才可能成功。
        Error::ApprovalUnavailable | Error::Cancelled => (
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorCode::ServiceUnavailable,
            "team.unavailable",
            "the capability is unavailable in this host",
        ),
        // 其余（运行、存储、邮箱、元数据、任务、内部不一致，以及只出现在建队/解散的
        // `TeamExists`/`MembersStillActive`）都是服务端失败。
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::ServerError,
            "team.server_error",
            "the team operation failed",
        ),
    };
    ApiError::new(status, category, detail)
        .expect("the status and category are a valid ApiError pair")
        .with_error_code(code)
        .with_details(cause_details(error.code()))
}

/// 把领域稳定码放进 `details.cause`：调用方按 `error_code` 分流，排障时仍能看到具体变体。
fn cause_details(code: &str) -> Map<String, Value> {
    let mut details = Map::new();
    details.insert("cause".to_owned(), Value::String(code.to_owned()));
    details
}

/// 读取并解码 JSON 请求体；超限与解码失败各自给出固定文案的 [`ApiError`]。
///
/// 超限沿用 `session-controller` 的口径：413 而不是 400（请求本身合法，只是太大）。
/// 解码库的错误文本会回显客户端提交的字段名与内容，因此不转述失败原因。
pub(crate) async fn read_json<T: DeserializeOwned>(body: Body) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                ApiErrorCode::InvalidRequest,
                "request body is too large",
            )
            .expect("413 allows the invalid-request category")
            .with_error_code("team.invalid_request")
        })?;
    serde_json::from_slice(&bytes).map_err(|_| validation("invalid JSON request body"))
}
