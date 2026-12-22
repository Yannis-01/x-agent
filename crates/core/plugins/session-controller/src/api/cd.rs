//! 切换会话工作目录的端点（`session.cd`），按对外 API 设计实现。
//!
//! 目录变更的业务实现由 session-meta-cwd 插件提供（`SessionMetaCwdService`）：本模块只负责接口，
//! 请求体按 core-wire 的 `SessionCdRequest` 解码，响应按 `SessionCdResponse` 契约组装，业务错误
//! 映射见 `super::cwd_error`。响应里的 `session` 先按会话投影生成 JSON，再派发 `post/session/get`
//! waterfall 补齐 `gitBranch` 等由领域插件维护的字段，与 GET 会话端点保持同一条投影链路。
//!
//! session-meta-cwd 是本插件的必选依赖：宿主没挂载它时本插件不激活，端点不会带病上线。

use super::{cwd_error, path_text};
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::session::service::SessionMetaCwdService;
use cordis_plugin_sdk::Context;
use core_contracts::SessionId;
use core_wire::requests::session::{SessionCdBody, SessionCdPath};
use core_wire::responses::session::SessionCdResponse;
use serde_json::{Value, json};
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
    root: Context,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let item = format!("{prefix}/session/{{sessionID}}/cd");
        http.register(ctx, Method::POST, &item, {
            let cwd = Arc::clone(&cwd);
            let root = root.clone();
            move |Path(SessionCdPath { session_id }): Path<SessionCdPath>,
                  Json(body): Json<SessionCdBody>| {
                let cwd = Arc::clone(&cwd);
                let root = root.clone();
                async move { cd(&cwd, &root, &session_id, body).await }
            }
        })?;
    }
    Ok(())
}

/// 切换会话工作目录。
///
/// `trust` 在契约里可省略，原样交给业务层：`Some(false)` 且目录未受信任时业务层返回
/// `NotTrusted`（HTTP 403），下面映射成 `forbidden`；`Some(true)` 把目录登记为受信任；缺省
/// （`None`）不拦截，保持向后兼容。
async fn cd(
    cwd: &SessionMetaCwdService,
    root: &Context,
    session_id: &str,
    body: SessionCdBody,
) -> Result<Json<Value>, ApiError> {
    let session_id = SessionId::from(session_id.to_owned());
    let directory = PathBuf::from(body.directory);
    let trust = body.trust;
    let change = cwd
        .api
        .set_cwd(&session_id, directory, trust)
        .await
        .map_err(cwd_error)?;
    let projection = super::session::session_projection(change.session);
    let mut response = json!(SessionCdResponse {
        session: projection.session,
        previous_directory: path_text(&change.previous_directory),
        directory: path_text(&change.directory),
        trusted: change.trusted,
    });
    // 先恢复原有整数计数，再由订阅方补充或改写会话字段。
    let mut session = response["session"].take();
    if let Some(size) = projection.file_size {
        session["fileSize"] = json!(size);
    }
    if let Some(count) = projection.message_count {
        session["messageCount"] = json!(count);
    }
    response["session"] = super::session::dispatch_info_get_waterfall(root, session).await;
    Ok(Json(response))
}
