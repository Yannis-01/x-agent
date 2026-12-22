//! 系统提示词段：把会话的额外工作目录告诉模型。
//!
//! 目录由本领域持有（会话级目录在内存里，持久化目录写用户配置），提示词组装不再接收目录清单
//! 入参：本插件注册自己的段落，异步按 `PromptOpts.session_id` 取数后渲染（段求值是异步的，
//! 需要读配置的目录层也不必走同步绕行）。
//!
//! 段落读取该会话当前生效的全部额外目录，与权限判断使用同一份目录集合：会话级目录（会话创建参数、
//! `session.addWorkingDirectory` 不持久化添加的目录）和按会话工作目录读出的各层配置目录。
//! 只渲染会话级目录时，`session.addWorkingDirectory` 选择持久化添加的目录只进用户级配置，
//! 模型看不到它，就会只在主工作目录下用相对路径找文件。
//!
//! 日志纪律：目录是绝对路径，不写入日志；失败只记固定事件名。

use std::{path::PathBuf, sync::Arc};

use crate::permission_evaluate::EvaluatePermission;
use crate::permission_evaluate::check_path_in_working_directory::normalize_path;
use context_management_contracts::context::context_prompt::{PromptOpts, PromptSection};
use context_management_contracts::context::service::ContextPromptService;
use cordis_plugin_sdk::{PluginRunContext, ResourceError};

/// 段名：与设计 §807 的动态段命名一致。
const SECTION_NAME: &str = "additional_working_directories";
/// 段优先级：排在环境信息（100）之前、压缩引导（若登记）之后。
const SECTION_PRIORITY: u32 = 90;
/// 诊断日志 target。
const LOG_TARGET: &str = "codeagent_permission";

/// 登记额外工作目录段；提示词服务缺席或已登记过时只跳过，不影响权限本身。
/// `engine` 与权限判断共用：段落渲染的目录集合就是判断时使用的目录集合。
pub(super) fn register(
    context: &PluginRunContext,
    engine: Arc<EvaluatePermission>,
) -> Result<(), std::io::Error> {
    let Ok(service) = context.service_snapshot::<ContextPromptService>() else {
        return Ok(());
    };
    let Ok(handle) = service.api.register_section(section(engine)) else {
        agent_telemetry::event!(Warn, "working_directories_section_not_registered");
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
                if service.api.unregister_section(handle).is_err() {
                    agent_telemetry::event!(Warn, "working_directories_section_unregister_failed");
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        { "error.type" = "section_unregister_failed" },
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
/// 只列额外目录：会话工作目录和原始工作目录已由环境信息段告诉模型，这里不重复。
fn section(engine: Arc<EvaluatePermission>) -> PromptSection {
    PromptSection::from_fn(
        SECTION_NAME,
        SECTION_PRIORITY,
        true,
        move |opts: &PromptOpts| {
            let engine = Arc::clone(&engine);
            let session_id = opts.session_id.to_string();
            Box::pin(async move {
                let directories = extra_directories(&engine, &session_id).await;
                render(&directories)
            })
        },
    )
}

/// 该会话当前生效的额外目录；会话没有记录时按没有目录处理。
async fn extra_directories(engine: &EvaluatePermission, session_id: &str) -> Vec<PathBuf> {
    let Ok(session) = engine.session_snapshot(session_id).await else {
        return Vec::new();
    };
    // 工作目录按规范化后的形式比较：目录集合里的路径已经规范化，而会话路径是原始值，
    // 直接比较会在大小写或 8.3 短名不同时把工作目录误当成额外目录。
    let working = session
        .session_paths
        .working_directory
        .as_deref()
        .map(normalize_path);
    let original = session
        .session_paths
        .original_working_directory
        .as_deref()
        .map(normalize_path);
    let working = working.as_deref();
    let original = original.as_deref();
    engine
        .working_directories(&session)
        .await
        .directories()
        .iter()
        .filter(|directory| {
            Some(directory.as_path()) != working && Some(directory.as_path()) != original
        })
        .cloned()
        .collect()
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
