use core_contracts::sse_event::{EventAppendError, EventAppendInput};

// 宿主负责把领域事件投影成公开载荷，运行时只保留业务事件及真实 Scope。
// 模型分片、内容块、工具调用结束、工具进度与文件变更都走类型化领域事件，
// 由总线在接收侧接纳；剩余变体是还没有类型化事件的 hook 审计事实。
pub enum RuntimePublicEvent {
    /// 单条 hook 执行的审计事实（对外 session.hook_execution）。
    HookExecution(HookExecutionFact),
    /// 一次触发归并后的输出事实（对外 session.hook_output）。
    HookOutput(HookOutputFact),
}

/// 单条 hook 执行事实。
#[derive(Clone, Debug, PartialEq)]
pub struct HookExecutionFact {
    /// 关联会话；进程级触发时为空。
    pub session_id: Option<core_contracts::SessionId>,
    /// hook 标识（注册 id 或回退 hook 名）。
    pub hook_id: String,
    /// hook 名称。
    pub hook_name: String,
    /// 声明式事件名（如 PreToolUse）。
    pub hook_event: String,
    /// 处理器类型（command/http/callback/prompt/agent/mcp_tool）。
    pub event_type: String,
    /// 归一化决策输出 JSON。
    pub output: Option<String>,
    /// 原始 stdout。
    pub stdout: Option<String>,
    /// 原始 stderr。
    pub stderr: Option<String>,
    /// 进程退出码。
    pub exit_code: Option<i32>,
    /// 执行结果（ok/error）。
    pub outcome: Option<String>,
}

/// 一次触发归并后的输出事实。
#[derive(Clone, Debug, PartialEq)]
pub struct HookOutputFact {
    /// 关联会话；进程级触发时为空。
    pub session_id: Option<core_contracts::SessionId>,
    /// 输出来源（事件名）。
    pub source: String,
    /// 批次结果 JSON。
    pub output: Option<String>,
    /// 批次是否成功。
    pub succeeded: bool,
    /// 首个 command 处理器的命令文本。
    pub command: Option<String>,
    /// 是否产生阻断决策。
    pub blocked: Option<bool>,
}

pub type RuntimeProjection =
    dyn Fn(&RuntimePublicEvent) -> Result<Option<EventAppendInput>, EventAppendError> + Send + Sync;
pub struct RuntimePublicEvents {
    pub project: std::sync::Arc<RuntimeProjection>,
}

impl cordis_rs::Service for RuntimePublicEvents {
    const NAME: &'static str = "codeagent.runtime-public-events";
}
