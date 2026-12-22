//! 会话工作目录切换的订阅者：会话切换目录后，MCP 的项目级配置改从新的目录读取。
//!
//! 项目级的服务器配置来自会话所在目录的 `.mcp.json` 和项目本地的设置。会话切换
//! 工作目录时，会话模块发布 `session-management/session/cwd_change`；这里收到后让
//! 登记表更换来源目录并重载连接：新目录里配置的服务器被连接，只在旧目录里配置的
//! 服务器被断开，用户级和运行时登记的服务器保持不动。
//!
//! MCP 的连接是整个进程共用的，所以更换来源目录对全部会话生效：以最近一次切换
//! 的目录为准。切换后的目录不受信任时，其中项目级的服务器不自动连接，要等用户
//! 显式连接（`mcp.connect`）。

use crate::registry::Registry;
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use cordis_plugin_sdk::{CallbackError, Listener, ListenerOptions, PluginRunContext};
use std::{io, sync::Arc};

/// 注册工作目录切换的监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(context: &PluginRunContext, registry: Arc<Registry>) -> io::Result<()> {
    // 事件由会话插件从它自己的上下文发出，所以要声明为全局监听才能收到。
    context
        .on::<SessionCwdChangeEvent>(
            Listener::<SessionCwdChangeEvent>::observer(
                move |_, envelope: EventEnvelope<SessionCwdChangePayload>| {
                    let registry = Arc::clone(&registry);
                    let directory = envelope.properties.directory.clone();
                    let trusted = envelope.properties.trusted;
                    async move {
                        let result = registry.switch_directory(directory, trusted).await;
                        if result.failed > 0 {
                            agent_telemetry::event!(
                                Warn,
                                "MCP servers could not fully follow the new working directory",
                            );
                            tracing::warn!(
                                failed = result.failed,
                                errors = ?result.errors,
                                "MCP servers could not fully follow the new working directory"
                            );
                        }
                        Ok::<(), CallbackError>(())
                    }
                },
            )
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(io::Error::other)
}
