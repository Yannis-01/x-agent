use hook_management_contracts::*;
use std::time::Duration;
pub(crate) fn command_concurrency() -> usize {
    use crate::env_access::{CONCURRENCY, DEFAULT_CONCURRENCY, ENVIRONMENT};
    ENVIRONMENT
        .integer(CONCURRENCY)
        .ok()
        .flatten()
        .unwrap_or(DEFAULT_CONCURRENCY) as usize
}
#[derive(Clone)]
pub(crate) struct ExecutionDefaults {
    command: Duration,
    http: Duration,
    prompt: Duration,
    agent: Duration,
    mcp: Duration,
    callback: Duration,
}
impl ExecutionDefaults {
    pub fn from_environment() -> Self {
        static DEFAULTS: std::sync::OnceLock<ExecutionDefaults> = std::sync::OnceLock::new();
        DEFAULTS.get_or_init(Self::load).clone()
    }
    fn load() -> Self {
        Self {
            command: read("COMMAND", 600000),
            http: read("HTTP", 600000),
            prompt: read("PROMPT", 30000),
            agent: read("AGENT", 600000),
            mcp: read("MCP_TOOL", 600000),
            callback: read("CALLBACK", 600000),
        }
    }
    pub fn for_handler(&self, handler: &HookHandler) -> Duration {
        match handler {
            HookHandler::Command { .. } => self.command,
            HookHandler::Http { .. } => self.http,
            HookHandler::Prompt { .. } => self.prompt,
            HookHandler::Agent { .. } => self.agent,
            HookHandler::McpTool { .. } => self.mcp,
            // Design 3.1.6.3.4: function handlers default to 5s.
            HookHandler::Callback { callback } if callback.mode == CallbackMode::Boolean => {
                Duration::from_secs(5)
            }
            HookHandler::Callback { .. } => self.callback,
        }
    }
}
fn read(kind: &str, default: u64) -> Duration {
    Duration::from_millis(
        crate::env_access::ENVIRONMENT
            .var(format!("CODEAGENT3_HOOK_{kind}_TIMEOUT_MS"))
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| (1..=3600000).contains(v))
            .unwrap_or(default),
    )
}

pub(crate) fn command_limiter() -> std::sync::Arc<tokio::sync::Semaphore> {
    static LIMIT: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    LIMIT
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(command_concurrency())))
        .clone()
}
