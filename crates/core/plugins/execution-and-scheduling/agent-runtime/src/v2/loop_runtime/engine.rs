//! 装配 Loop 的扩展、宿主和工具权限，为每次 Run 创建独立句柄。

use super::{DefaultLoopHandle, LoopExtension};
use agent_runtime_contracts::execution_and_scheduling::{LoopCreateError, LoopInput};
use agent_runtime_contracts::services::execution_and_scheduling::LoopFactory;
use cordis_plugin_sdk::PluginRunContext;
use std::sync::Arc;
use tool_execution_contracts::ToolAuthority;

/// `LoopPayload.extras` 里约定给轮间通知使用的键。
///
/// 监听器把一条要在下一个 Turn 开始前写入会话的消息正文放在这个键下；Loop 取走后写入会话，
/// 之后这个键不再出现。正文原样写入；一次只保留最后设置的正文。
pub const LOOP_NOTICE_EXTRAS_KEY: &str = "loop.notice";

/// 复用已装配的阶段服务和扩展，每次创建句柄时重新绑定 Run。
///
/// 限额不在这里配置：每次 Run 的限额随它的输入给出（`LoopInput.limits`）。
#[derive(Clone)]
pub struct LoopEngine {
    /// 按调用顺序排列的本地扩展。
    pub(super) extensions: Vec<Arc<dyn LoopExtension>>,
    /// Loop 所处 Cordis 宿主的运行上下文；创建句柄时按值复制，未注入时为 `None`。
    pub(super) plugin_ctx: Option<PluginRunContext>,
    /// 宿主签发的工具权限域；工具目录查询与调用按它的根作用域发起。
    /// 未注入时不访问 Tool Runtime，只保留内置工具。
    pub(super) tool_authority: Option<Arc<ToolAuthority>>,
}
impl Default for LoopEngine {
    /// 创建使用默认配置的引擎。
    fn default() -> Self {
        Self::new()
    }
}
impl LoopEngine {
    /// 创建尚未注册扩展或绑定宿主的引擎。
    pub fn new() -> Self {
        Self {
            extensions: Vec::new(),
            plugin_ctx: None,
            tool_authority: None,
        }
    }
    /// 安装接管确认，保证优先于其他扩展。
    pub(crate) fn with_input_confirmation(mut self, extension: Arc<dyn LoopExtension>) -> Self {
        self.extensions.insert(0, extension);
        self
    }

    /// 按优先级注册扩展，同一优先级保持原注册顺序。
    pub fn with_extension(mut self, extension: Arc<dyn LoopExtension>) -> Self {
        self.extensions.push(extension);
        self.extensions.sort_by_key(|e| e.priority());
        self
    }
    /// 绑定宿主签发的工具权限域；工具目录查询与调用都按它发起。
    ///
    /// 未注入时不访问 Tool Runtime，模型发起的每个工具调用都按不支持的工具拒绝。
    pub fn with_tool_authority(mut self, authority: Arc<ToolAuthority>) -> Self {
        self.tool_authority = Some(authority);
        self
    }
    /// 绑定 Loop 所处 Cordis 宿主的运行上下文；之后创建的每个句柄都携带它。
    pub fn with_plugin_ctx(mut self, plugin_ctx: PluginRunContext) -> Self {
        self.plugin_ctx = Some(plugin_ctx);
        self
    }
}

impl LoopEngine {
    /// 通知事件发布失败只记一条调试日志；事件发布失败不影响运行。
    pub(super) fn report_emit_failure(
        event: &'static str,
        emitted: Result<(), cordis_plugin_sdk::DispatchError>,
    ) {
        if let Err(error) = emitted {
            agent_telemetry::event!(Debug, "runtime_event_emit_failed");
            tracing::debug!(
                target: super::LOG_TARGET,
                event,
                "error.type" = crate::v2::runtime::dispatch_error_type(&error),
                "runtime_event_emit_failed"
            );
        }
    }
}

impl LoopFactory for LoopEngine {
    type Handle = DefaultLoopHandle;

    /// 绑定本次输入，创建独立的一次性句柄。
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        // 公开事件的归属由总线在接收侧按会话目录解析；运行时不再持有事件作用域。
        Ok(DefaultLoopHandle::new(input, self.clone()))
    }
}
