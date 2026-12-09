//! `session-archive` 的 Cordis 适配入口：装配 [`SessionArchive`]，发布 `SessionArchiveService`，
//! 并注册删除会话的端点。
//!
//! 服务类型由契约层 `context-management-contracts` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 注册端点并提供服务实例；
//! 调用方只依赖契约层即可按 `SessionArchiveService::NAME` 解析，不需要依赖本插件。
//!
//! 依赖：`SessionService` 与 `SessionMetaTagService` 是必需的；`SessionMetaTitleService` 缺席时
//! 删除不等待标题生成，`HttpServerService` 缺席时不注册端点。
//!
//! 端点归属：删除会话（`DELETE /api/v{1,2}/session/{session_id}`）由本插件注册。会话插件若要
//! 依赖归档服务会形成循环依赖，所以由提供归档服务的这一侧注册。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaTagService, SessionMetaTitleService, SessionService,
};
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, ResourceError, Service, ServiceLookupError,
};
use core_runtime_services::http_server::HttpServerService;

#[path = "session_archive_http.rs"]
mod session_archive_http;

use crate::codeagent::session_archive::SessionArchive;

/// `session-archive` 的 Cordis 入口。
pub struct SessionArchivePlugin;

/// `apply` 阶段的失败。
#[derive(Debug, thiserror::Error)]
pub enum SessionArchivePluginError {
    /// 必需服务在装配期间被撤回或不可解析。
    #[error("session archive dependency unavailable: {0}")]
    Lookup(#[from] ServiceLookupError),
    /// 服务发布失败。
    #[error("session archive resource registration failed: {0}")]
    Resource(#[from] ResourceError),
    /// HTTP 端点注册失败。
    #[error("session archive http endpoint registration failed: {0}")]
    Http(#[from] std::io::Error),
}

impl Plugin for SessionArchivePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionArchivePluginError;

    fn name(&self) -> &str {
        SessionArchiveService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 归档经标签服务写入；删除与会话查询经会话服务。标题服务可选：缺席时删除不等待标题生成。
        InjectSpec::none()
            .require::<SessionService>()
            .require::<SessionMetaTagService>()
            .optional::<SessionMetaTitleService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), SessionArchivePluginError> {
        let archive = SessionArchive::new(
            context.service_snapshot::<SessionService>()?,
            context.service_snapshot::<SessionMetaTagService>()?,
        );
        // 标题服务可选：没有它时删除前不等待标题生成。
        let archive = match context.service_snapshot::<SessionMetaTitleService>() {
            Ok(titles) => archive.with_titles(titles),
            Err(_) => archive,
        };
        let archive = Arc::new(archive);
        // HTTP 服务可选：没有它时本插件不注册端点。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            session_archive_http::register(&context, &registrar, Arc::clone(&archive))?;
        }
        context.provide(Arc::new(SessionArchiveService {
            api: Box::new((*archive).clone()),
        }))?;
        Ok(())
    }
}
