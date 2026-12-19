//! `session-export` 的 Cordis 适配入口：装配导出器并注册 v2 导出端点。
//!
//! 导出的业务实现在 [`codeagent::session_export`](crate::codeagent::session_export)：它只经
//! `transcript` 读取固定修订的原始历史，并经 `session` / `session-meta` 解析输出目录与标题。
//! 本插件不发布服务、不持有业务状态，只把 `POST /api/v2/session/{session_id}/export` 注册到当前
//! 运行代次的路由表，代次退役时随插件一起撤销。
//!
//! 依赖：`TranscriptService` 与 `SessionService` 是必需的；`SessionMetaService` 缺席时缺省文件名
//! 只回退到首条用户消息，`HttpServerService` 缺席时不注册端点。`SessionMediaService` 缺席时
//! 引用可用性一律标为未验证（引用清单的三态判定属设计外能力，见 `codeagent::session_export`）。
//!
//! TODO(session-export): 尚未发布类型化 Service 槽——按仓库约定 Service 槽声明在契约层
//! （`context-management-contracts` / CodeAgentContracts），不在责任田内；契约补齐后由本插件
//! `provide` 导出能力句柄，进程内调用方即可不经 HTTP 触发导出。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session::service::SessionMediaService;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ServiceLookupError};
use core_runtime_services::http_server::HttpServerService;

#[path = "session_export_http.rs"]
mod session_export_http;

use crate::codeagent::session_export::{ManagedReferences, SessionExport};

/// 插件名：本插件不发布服务，名字只用于标识与日志。
const PLUGIN_NAME: &str = "codeagent.session-export";

/// `session-export` 的 Cordis 入口。
pub struct SessionExportPlugin;

/// `apply` 阶段的失败。
#[derive(Debug, thiserror::Error)]
pub enum SessionExportPluginError {
    /// 必需服务在装配期间被撤回或不可解析。
    #[error("session export dependency unavailable: {0}")]
    Lookup(#[from] ServiceLookupError),
    /// HTTP 端点注册失败。
    #[error("session export http endpoint registration failed: {0}")]
    Http(#[from] std::io::Error),
}

impl Plugin for SessionExportPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionExportPluginError;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<TranscriptService>()
            .require::<SessionService>()
            .optional::<SessionMetaService>()
            .optional::<SessionMediaService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), SessionExportPluginError> {
        let mut export = SessionExport::new(context.service_snapshot::<TranscriptService>()?)
            .with_sessions(context.service_snapshot::<SessionService>()?);
        // 元数据服务可选：没有它时缺省文件名不查标题元数据。
        if let Ok(metas) = context.service_snapshot::<SessionMetaService>() {
            export = export.with_metas(metas);
        }
        // 会话媒体可选：没有它时引用清单里的可用性一律未验证。
        if let Ok(media) = context.service_snapshot::<SessionMediaService>() {
            export = export.with_references(std::sync::Arc::new(ManagedReferences::new(media)));
        }
        let export = Arc::new(export);
        // HTTP 服务可选：没有它时本插件不注册端点。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            session_export_http::register(&context, &registrar, export)?;
        }
        Ok(())
    }
}
