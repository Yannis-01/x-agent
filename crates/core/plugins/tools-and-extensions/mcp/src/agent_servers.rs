//! 代理定义里声明的 MCP 服务器（`mcpServers` 字段）。
//!
//! 派发层把一份代理定义整理成实例配置；运行时在每次循环开始之前，用通知事件
//! `agent-runtime/agent.loop_start` 把实例配置发给订阅方，由订阅方自行处理其中的
//! 字段。本模块订阅这个事件，为带定义的代理处理实例配置里的 `mcp_servers`：
//!
//! - **按名称引用**的服务器：它是用户已经配置的服务器，这里不改变它的连接状态。
//!   连接接口会把等待审批的服务器记为已批准，并把它从停用列表里移除；审批和停用
//!   是用户自己的决定，不因为一份定义而改变。服务器已经连接时，它的工具照常可用。
//! - **内联定义**的服务器：登记为只在运行时保存的服务器并连接它。名称是
//!   `agent:<代理类型>:<会话的哈希>-<序号>`，同一个进程里不会重名。
//!
//! 代理实例关闭时（`agent-runtime/agent.disposed`），移除为它登记的全部服务器。
//!
//! 两个限制：
//!
//! - 项目级目录里的代理定义可能来自克隆下来的代码仓库，直接启动其中声明的命令，
//!   会绕过项目 `.mcp.json` 要经过的审批。所以只为用户级、内置和插件来源的定义
//!   登记内联服务器；定义的来源查不到时也不登记。
//! - 服务器的工具登记给整个进程使用。代理运行期间，同一进程里的其他会话也能看到
//!   这些工具。要让工具只对这个代理可见，需要工具运行时支持按会话限定工具。

use agent_runtime_contracts::execution_and_scheduling::{AgentContext, AgentPresenterMcpServer};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentDisposedEvent, AgentLoopStartEvent,
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{
    CallbackError, Listener, ListenerOptions, PluginRunContext, ServiceVisibility,
};
use mcp_contracts::{McpAddRequest, McpAddSource, McpError, McpScope, McpService};
use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};
use subagent_management_contracts::{AgentSource, SubagentCatalogService};

/// 内联服务器登记时使用的名称前缀，完整的形式是 `agent:<代理类型>:<会话的哈希>-<序号>`。
const NAME_PREFIX: &str = "agent";

/// 配置里没有写 `type` 时按本地进程处理，与插件携带的服务器相同。
const DEFAULT_TYPE: &str = "stdio";

/// 各个代理实例登记的内联服务器：会话标识到服务器名称。
///
/// 登记发生在 `agent.loop_start` 的订阅方里，移除发生在 `agent.disposed` 的订阅方里，
/// 两者可能在不同的线程上，所以用一把短时间持有的锁。
#[derive(Default)]
struct Registered {
    sessions: Mutex<BTreeMap<String, Vec<String>>>,
}

impl Registered {
    /// 记下一个代理实例登记的服务器。
    fn push(&self, session: &str, name: String) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.entry(session.to_owned()).or_default().push(name);
        }
    }

    /// 取出并清除一个代理实例登记的全部服务器。
    fn take(&self, session: &str) -> Vec<String> {
        self.sessions
            .lock()
            .ok()
            .and_then(|mut sessions| sessions.remove(session))
            .unwrap_or_default()
    }
}

/// 订阅代理的开始和关闭事件：开始时为它登记定义里声明的内联服务器，关闭时移除。
///
/// 子代理目录由另一个插件发布，并且晚于本插件挂载，所以在事件到达时再查找它，
/// 用来判断定义的来源。运行时的通知事件从运行时根上下文发出，订阅时要声明为全局
/// 监听才能收到。
///
/// # Errors
///
/// 事件监听登记失败时返回错误。
pub(crate) fn mount(context: &PluginRunContext, service: McpService) -> io::Result<()> {
    let registered = Arc::new(Registered::default());
    let observing = Arc::clone(&registered);
    let adding = service.clone();
    // 事件上下文在激活之后仍然可以用来查找已发布的服务。
    let lookup = context.context().clone();
    context
        .on::<AgentLoopStartEvent>(
            Listener::<AgentLoopStartEvent>::observer(move |_, payload| {
                let registered = Arc::clone(&observing);
                let service = adding.clone();
                let catalog = lookup
                    .reflect()
                    .get::<SubagentCatalogService>(ServiceVisibility::Published)
                    .ok()
                    .flatten();
                async move {
                    register(
                        &service,
                        &registered,
                        catalog.as_deref(),
                        &payload.properties.agent_context,
                    )
                    .await;
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    let removing = service;
    context
        .on::<AgentDisposedEvent>(
            Listener::<AgentDisposedEvent>::observer(move |_, payload| {
                let registered = Arc::clone(&registered);
                let service = removing.clone();
                async move {
                    let session = payload.properties.identity.session_id.to_string();
                    for name in registered.take(&session) {
                        if let Err(error) = service.remove(&name, Some(McpScope::Dynamic)).await
                            && !matches!(error, McpError::NotFound(_))
                        {
                            agent_telemetry::event!(
                                Warn,
                                "an MCP server registered for an agent could not be removed",
                            );
                            tracing::warn!(
                                server = %name,
                                %error,
                                "an MCP server registered for an agent could not be removed"
                            );
                        }
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(io::Error::other)
}

/// 为一次运行开始时的实例配置登记它声明的内联服务器。
///
/// 某一台服务器登记失败不影响其余的服务器。连接失败不在这里体现：登记接口在写入
/// 配置之后立即返回，连接在后台进行，失败记在那台服务器的状态里。
async fn register(
    service: &McpService,
    registered: &Registered,
    catalog: Option<&SubagentCatalogService>,
    context: &AgentContext,
) {
    let Some(servers) = context.presenter.mcp_servers.as_ref() else {
        return;
    };
    let session = context.identity.session_id.to_string();
    let source = catalog
        .and_then(|catalog| catalog.get(&context.agent_type).ok())
        .map(|definition| definition.source);
    for (index, server) in servers.iter().enumerate() {
        let AgentPresenterMcpServer::Inline(fields) = server else {
            continue;
        };
        if !inline_allowed(source) {
            agent_telemetry::event!(
                Warn,
                "an inline MCP server of an agent definition was not registered: inline servers are only registered for user, built-in and plugin definitions",
            );
            tracing::warn!(
                agent_type = %context.agent_type,
                source = ?source,
                index,
                "an inline MCP server of an agent definition was not registered: \
                 inline servers are only registered for user, built-in and plugin definitions"
            );
            continue;
        }
        let name = registered_name(&context.agent_type, &session, index);
        let request = match inline_request(name.clone(), fields, &session) {
            Ok(request) => request,
            Err(reason) => {
                agent_telemetry::event!(
                    Warn,
                    "an inline MCP server of an agent definition is invalid",
                );
                tracing::warn!(
                    agent_type = %context.agent_type,
                    index,
                    reason = %reason,
                    "an inline MCP server of an agent definition is invalid"
                );
                continue;
            }
        };
        match service.add(request).await {
            Ok(_) => registered.push(&session, name),
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "an inline MCP server of an agent definition could not be registered",
                );
                tracing::warn!(
                    agent_type = %context.agent_type,
                    server = %name,
                    %error,
                    "an inline MCP server of an agent definition could not be registered"
                )
            }
        }
    }
}

/// 这个来源的定义是否可以登记内联服务器，见模块说明。
fn inline_allowed(source: Option<AgentSource>) -> bool {
    matches!(
        source,
        Some(AgentSource::User | AgentSource::Builtin | AgentSource::Plugin)
    )
}

/// 内联服务器登记时使用的名称。
fn registered_name(agent_type: &str, session: &str, index: usize) -> String {
    format!(
        "{NAME_PREFIX}:{agent_type}:{:016x}-{index}",
        fingerprint(session)
    )
}

/// 会话标识的 64 位指纹（FNV-1a）。名称里不放会话标识本身，避免超过名称的长度上限。
fn fingerprint(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 把定义里的一项内联配置变成登记请求。请求只在运行时保存，不写入设置文件。
fn inline_request(
    name: String,
    fields: &BTreeMap<String, serde_json::Value>,
    session: &str,
) -> Result<McpAddRequest, String> {
    let mut value = serde_json::to_value(fields).map_err(|error| error.to_string())?;
    if let Some(object) = value.as_object_mut() {
        object
            .entry("type")
            .or_insert_with(|| serde_json::Value::String(DEFAULT_TYPE.to_owned()));
    }
    let parsed = crate::config::parse_server(&value)?;
    Ok(McpAddRequest {
        name,
        source: McpAddSource::Config {
            transport: parsed.transport,
            tool_overrides: parsed.tool_overrides,
        },
        scope: None,
        overwrite: true,
        persist: false,
        session_id: Some(session.to_owned()),
    })
}

#[cfg(test)]
#[path = "../tests/unit/agent_servers/tests.rs"]
mod tests;
