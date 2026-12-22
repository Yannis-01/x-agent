//! 条件技能的激活：工具开始读写文件时，把文件的路径交给技能目录。
//!
//! 带 `paths` 的技能在被读写的文件匹配之前不能使用。工具运行时在每次工具开始
//! 执行时发布 `tool.execute.running`，这里订阅它，取出被操作的文件路径，交给
//! 技能目录激活路径匹配的技能。激活之后，技能出现在下一次请求的清单里，并
//! 在一次轮询之后成为斜杠命令。
//!
//! 只有读写文件的工具会触发激活。订阅失败只记为插件的启动错误，不影响其他
//! 功能；单次激活失败只记一条日志。

use cordis_plugin_sdk::{CallbackError, Listener, ListenerOptions, PluginRunContext};
use serde_json::Value;
use skill_command_contracts::{ExtensionError, SkillCatalogService};
use std::path::PathBuf;
use std::sync::Arc;
use tool_execution_contracts::services::tool_runtime::{ToolRunningEvent, ToolRunningNotice};

/// 被调用时可能读写文件的工具。
const FILE_TOOLS: [&str; 3] = ["Read", "Edit", "Write"];
/// 文件工具的参数里存放文件路径的键。
const PATH_ARGUMENT: &str = "file_path";

/// 订阅工具开始执行的事件。
pub(crate) fn mount(
    context: &PluginRunContext,
    catalog: Arc<SkillCatalogService>,
) -> Result<(), ExtensionError> {
    context
        .on::<ToolRunningEvent>(
            Listener::observer(move |_, notice: ToolRunningNotice| {
                let catalog = Arc::clone(&catalog);
                async move {
                    if let Some(path) = file_path(
                        notice.call.name.as_str(),
                        notice.registration.subject_path(),
                        &notice.effective_arguments,
                    ) {
                        // 读取技能清单要访问文件，放到阻塞线程池上。
                        let activated = tokio::task::spawn_blocking(move || {
                            catalog.activate_for_paths(&[path], None)
                        })
                        .await;
                        match activated {
                            Ok(Ok(names)) if !names.is_empty() => {
                                agent_telemetry::event!(Info, "conditional skills activated");
                                tracing::info!(skills = ?names, "conditional skills activated");
                            }
                            Ok(Ok(_)) => {}
                            Ok(Err(error)) => {
                                agent_telemetry::event!(Warn, "conditional skills not activated");
                                tracing::warn!(error = %error, "conditional skills not activated");
                            }
                            Err(error) => {
                                agent_telemetry::event!(
                                    Warn,
                                    "conditional skills activation task failed",
                                );
                                tracing::warn!(error = %error, "conditional skills activation task failed");
                            }
                        }
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}

/// 一次工具调用所操作的文件。优先使用工具在登记时声明的对象路径，其次使用
/// 参数里的 `file_path`；不是文件工具，或者没有文件路径时返回 `None`。
fn file_path(tool: &str, subject: Option<&str>, arguments: &Value) -> Option<PathBuf> {
    if !FILE_TOOLS
        .iter()
        .any(|candidate| codeagent_extension_assets::tool_names_equal(tool, candidate))
    {
        return None;
    }
    subject
        .or_else(|| arguments.get(PATH_ARGUMENT).and_then(Value::as_str))
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
#[path = "../tests/unit/conditional/tests.rs"]
mod tests;
