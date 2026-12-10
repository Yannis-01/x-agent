//! 切换会话工作目录的端点（`session.cd`），按对外 API 设计实现。
//!
//! 目录变更的业务实现由 session-meta-cwd 插件提供（`SessionMetaCwdService`）：本模块只负责接口，
//! 请求体按 core-wire 的 `SessionCdRequest` 解码，响应按 `SessionCdResponse` 组装，业务错误映射见
//! `super::cwd_error`。
//!
//! session-meta-cwd 是本插件的必选依赖：宿主没挂载它时本插件不激活，端点不会带病上线。

use super::{cwd_error, path_text};
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::session::service::SessionMetaCwdService;
use context_management_contracts::session::session_meta_cwd::CwdChange;
use core_contracts::SessionId;
use core_wire::requests::session::SessionCdBody;
use core_wire::responses::session::SessionCdResponse;
use std::{io, path::PathBuf, sync::Arc};

/// 切换工作目录的 V1 与 V2 路径，处理相同。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// 把 `cd` 端点注册到当前运行代次的 HTTP 路由上，V1 与 V2 各注册一次。
///
/// `cwd` 是本代次解析到的 session-meta-cwd 服务快照：它随代次一起退役，路由撤销后不再被访问。
pub fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    cwd: Arc<SessionMetaCwdService>,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let item = format!("{prefix}/session/{{session_id}}/cd");
        http.register(ctx, Method::POST, &item, {
            let cwd = Arc::clone(&cwd);
            move |Path(session_id): Path<String>, Json(body): Json<SessionCdBody>| {
                let cwd = Arc::clone(&cwd);
                async move { cd(&cwd, &session_id, body).await }
            }
        })?;
    }
    Ok(())
}

/// 切换会话工作目录。
///
/// `trust` 在契约里可省略，原样交给业务层。信任检查尚未接入（见 `SessionMetaCwdApi::set_cwd` 的
/// `TODO(trust-check)`）：接入后，未受信任的目录且 `trust` 缺省或为 `false` 时返回 `NotTrusted`
/// （HTTP 403）。
async fn cd(
    cwd: &SessionMetaCwdService,
    session_id: &str,
    body: SessionCdBody,
) -> Result<Json<SessionCdResponse>, ApiError> {
    let session_id = SessionId::from(session_id.to_owned());
    let directory = PathBuf::from(body.directory);
    let trust = body.trust.unwrap_or(false);
    let change = cwd
        .api
        .set_cwd(&session_id, directory, trust)
        .await
        .map_err(cwd_error)?;
    Ok(Json(cd_response(&change)))
}

/// 把业务层的结果组装成 `SessionCdResponse`。
///
/// 响应的 `session` 由会话模块的类型化映射组装：可选字段缺席时省略，不会写成 `null`。
fn cd_response(change: &CwdChange) -> SessionCdResponse {
    SessionCdResponse {
        session: super::session::wire_session(&change.session),
        previous_directory: path_text(&change.previous_directory),
        directory: path_text(&change.directory),
        trusted: change.trusted,
    }
}
