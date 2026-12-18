//! 系统提示词段：把会话的额外工作目录告诉模型。
//!
//! 目录由本领域持有（会话级目录在内存里，持久化目录写用户配置），提示词组装不再接收目录清单
//! 入参：本插件注册自己的段落，异步按 `PromptOpts.session_id` 取数后渲染（段求值是异步的，
//! 需要读配置的目录层也不必走同步绕行）。
//!
//! 段落只读会话级目录：那是「本次会话额外允许的工作目录」，与会话创建参数、`session.addWorkingDirectory`
//! 一一对应；配置文件里的目录属于权限判定口径，不重复塞进提示词。
//!
//! 日志纪律：目录是绝对路径，不写入日志；失败只记固定事件名。

use std::sync::Arc;

use context_management_contracts::context::context_prompt::{
    ContextPromptApi, PromptOpts, PromptSection,
};
use context_management_contracts::context::service::ContextPromptService;
use cordis_plugin_sdk::{PluginRunContext, ResourceError};

use crate::permission_evaluate::SessionAdditionalDirectories;

/// 段名：与设计 §807 的动态段命名一致。
const SECTION_NAME: &str = "additional_working_directories";
/// 段优先级：排在环境信息（100）之前、压缩引导（若登记）之后。
const SECTION_PRIORITY: u32 = 90;
/// 诊断日志 target。
const LOG_TARGET: &str = "codeagent_permission";

/// 登记额外工作目录段；提示词服务缺席或已登记过时只跳过，不影响权限本身。
pub(super) fn register(
    context: &PluginRunContext,
    session_directories: Arc<SessionAdditionalDirectories>,
) -> Result<(), std::io::Error> {
    let Ok(service) = context.service_snapshot::<ContextPromptService>() else {
        return Ok(());
    };
    let Ok(handle) = service.api.register_section(section(session_directories)) else {
        tracing::warn!(
            target: LOG_TARGET,
            error_type = "section_registration_failed",
            "working_directories_section_not_registered"
        );
        return Ok(());
    };
    context
        .defer(
            "permission-working-directories-section",
            move || async move {
                if let Err(error) = service.api.unregister_section(handle) {
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        error = ?error,
                        "working_directories_section_unregister_failed"
                    );
                }
                Ok::<(), ResourceError>(())
            },
        )
        .map_err(std::io::Error::other)?;
    Ok(())
}

/// 额外工作目录段：目录可随时增删，按易失段每轮重算。
fn section(session_directories: Arc<SessionAdditionalDirectories>) -> PromptSection {
    PromptSection::from_fn(
        SECTION_NAME,
        SECTION_PRIORITY,
        true,
        move |opts: &PromptOpts| {
            let directories = session_directories.get(opts.session_id.as_str());
            Box::pin(async move { render(&directories) })
        },
    )
}

/// 段落正文：没有目录时返回空串，由空段过滤丢弃。
fn render(directories: &[std::path::PathBuf]) -> String {
    if directories.is_empty() {
        return String::new();
    }
    let mut text = String::from("# Additional working directories\n");
    for directory in directories {
        text.push_str("- ");
        text.push_str(&directory.display().to_string());
        text.push('\n');
    }
    text.trim_end().to_string()
}
