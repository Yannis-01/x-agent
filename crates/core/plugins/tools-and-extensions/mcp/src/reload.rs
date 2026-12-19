//! `server.reload` 的订阅者：重载 MCP 时重新读取各个来源的配置以及启停、
//! 策略列表，让作用域内的连接与之一致，并报告结果。
//!
//! 平时配置在每次查询状态时都会重新读取，但连接只在启动时建立一次。重载
//! 让连接赶上配置的变化：
//!
//! - 配置里已经没有的服务器被断开；
//! - 应当连接、但尚未连接，或者连接所用的配置已经变化的服务器重新连接；
//! - 应当连接、并且配置没有变化的服务器保持不动，不重启进程。
//!
//! MCP 的项目级配置取自当前的配置目录：启动时是服务的工作目录，之后跟随客户端使用的
//! 目录——接口请求里带的 `directory`（见 `http` 模块）和会话切换后的新目录（见 `cwd`
//! 模块）。
//! 作用域 `user` 只处理用户级的服务器，`project` 处理项目级和项目本地的服务器，
//! `all` 处理全部。

use crate::registry::{Registry, ReloadScopes};
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_runtime_services::server_lifecycle::{
    ReloadPartResult, ReloadRequested, ReloadScope, ReloadType,
};
use std::{io, sync::Arc};

/// 注册 MCP 重载的监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(context: &PluginRunContext, registry: Arc<Registry>) -> io::Result<()> {
    context
        .on(Listener::<ReloadRequested>::responder(move |_, request| {
            let registry = Arc::clone(&registry);
            async move {
                if request.target != ReloadType::Mcp {
                    return Ok(None);
                }
                let scopes = match request.scope {
                    ReloadScope::User => ReloadScopes::User,
                    ReloadScope::Project => ReloadScopes::Project,
                    ReloadScope::All => ReloadScopes::All,
                };
                let reloaded = registry.reload(scopes).await;
                Ok(Some(ReloadPartResult {
                    success: reloaded.refreshed,
                    failed: reloaded.failed,
                    errors: reloaded.errors,
                }))
            }
        }))
        .map(|_| ())
        .map_err(io::Error::other)
}
