//! context-prompt 的组装顺序、分段缓存、易失段按轮重算、保护段恢复、生命周期事件、
//! 极简模式与 transform 扩展 hook。

mod support;

use codeagent_plugin_session_management::codeagent::context_prompt::ContextPrompt;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt::ContextPromptPlugin;
use context_management_contracts::session_management::context::context_prompt::{
    ContextPromptApi, PostSystemPromptHook, PromptOpts, PromptSection,
    SystemPromptTransformDecision, TransformHookInput,
};
use context_management_contracts::session_management::pending_deps::ModelId;
use context_management_contracts::session_management::pending_deps::ToolsContext;
use context_management_contracts::session_management::pending_deps::{QuerySource, ToolUseContext};
use context_management_contracts::session_management::pending_deps::{
    SessionStartEvent, SessionStartPayload, SessionStartSource, TurnStartEvent, TurnStartPayload,
};
use context_management_contracts::session_management::service::context::ContextPromptService;
use context_management_contracts::session_management::service::context::context_prompt::SystemPromptTransformEvent;
use context_management_contracts::session_management::service::session::SessionClosedEvent;
use context_management_contracts::session_management::session::SessionClosedPayload;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{CallbackError, Listener, ListenerOptions, PluginRunContext, Runtime};
use core_contracts::{CancellationToken, SessionId, TurnId};
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `CODEAGENT3_SIMPLE` 是进程级环境变量，而本文件的测试默认并行运行：
/// 串行化全部测试，避免极简模式测试的窗口期内其它测试拿到极简提示词。
///
/// 每个测试在异步准备完成后、首次登记或组装提示词之前取锁；`get_system_prompt`
/// 为异步调用；async mutex 串行化测试中的所有组装，避免环境变量窗口期互相污染。
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().await
}

fn opts(model: &str) -> PromptOpts {
    PromptOpts {
        tools: ToolsContext::default(),
        model: ModelId(model.into()),
        additional_working_directories: Vec::new(),
        mcp_clients: Vec::new(),
        cwd: None,
    }
}

fn named_section(name: &'static str, priority: u32, text: &'static str) -> PromptSection {
    PromptSection {
        name: name.to_string(),
        priority,
        cache_break: false,
        get_prompt: Arc::new(move |_| text.to_string()),
    }
}

fn section(priority: u32, text: &'static str) -> PromptSection {
    named_section("test", priority, text)
}

/// 每次求值计数加一并输出 `"s"` 的段落，用于观察分段缓存是否生效。
fn counting_section(priority: u32, counter: Arc<AtomicUsize>) -> PromptSection {
    PromptSection {
        name: "counting".to_string(),
        priority,
        cache_break: false,
        get_prompt: Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            "s".to_string()
        }),
    }
}

/// 易失段：每次求值计数加一，用于观察按轮重算。
fn volatile_section(priority: u32, counter: Arc<AtomicUsize>) -> PromptSection {
    PromptSection {
        name: "volatile".to_string(),
        priority,
        cache_break: true,
        get_prompt: Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            "v".to_string()
        }),
    }
}

/// `turn.start` 载荷：只关心会话 ID，其余字段取最小构造。
fn turn_start(session: &SessionId) -> TurnStartPayload {
    TurnStartPayload {
        session_id: session.clone(),
        turn_id: TurnId::new("turn-test"),
        model: ModelId("test-model".to_string()),
        input: "hi".to_string(),
        tool_use_context: ToolUseContext {
            cancellation: CancellationToken::new(),
            agent_id: None,
        },
        ide_selection: None,
        queued_commands: Vec::new(),
        messages: Vec::new(),
        query_source: QuerySource("test".to_string()),
    }
}

/// 内置段的产品前言（`ContextPrompt::new` 注册的 `product_preamble`）。
fn builtin_preamble() -> String {
    "CodeAgent — an interactive CLI coding agent for software engineering tasks.".to_string()
}

/// 内置段的环境信息（`ContextPrompt::new` 注册的 `env_info_simple`）：cwd 与当天日期。
fn builtin_env(cwd: Option<&str>) -> String {
    format!(
        "Working directory: {}\nToday's date: {}",
        cwd.unwrap_or("unknown"),
        chrono::Local::now().date_naive()
    )
}

/// 期望的完整提示词：可选模板 + 产品前言 + 测试段（按 priority 输出顺序）+ 环境信息。
fn expected_prompt(template: Option<&str>, segments: &[&str]) -> Vec<String> {
    let mut prompt: Vec<String> = template.map(|text| text.to_string()).into_iter().collect();
    prompt.push(builtin_preamble());
    prompt.extend(segments.iter().map(|segment| segment.to_string()));
    prompt.push(builtin_env(None));
    prompt
}

/// 在段落数组末尾追加一段文本的后置 hook。
fn append_hook(text: &'static str) -> PostSystemPromptHook {
    PostSystemPromptHook {
        hook: Arc::new(move |mut segments, _opts| {
            segments.push(text.to_string());
            segments
        }),
    }
}

/// 直接构造业务实例，用于不依赖真实插件挂载的组装与缓存测试。
async fn direct_prompt() -> (Runtime, ContextPrompt) {
    let (runtime, root) = support::runtime();
    let (run, _fiber) = support::plugin_run_context(&root).await;
    (runtime, ContextPrompt::new(run))
}

/// 挂载一个订阅 `experimental.chat.system.transform` 的测试插件与真实的
/// `ContextPromptPlugin`，返回已发布的提示词服务。
async fn mounted_prompt(
    subscriber: Listener<SystemPromptTransformEvent>,
) -> (Runtime, Arc<ContextPromptService>) {
    let (runtime, root) = support::runtime();
    root.plugin(
        FunctionPlugin::new(
            "test.transform",
            move |ctx: PluginRunContext, _: Arc<()>| {
                ctx.on(subscriber.clone().options(ListenerOptions::global()))
                    .unwrap();
                async { Ok::<_, Infallible>(()) }
            },
        ),
        (),
    )
    .await
    .unwrap();
    root.plugin(ContextPromptPlugin, ()).await.unwrap();
    let service = root.reflect().get::<ContextPromptService>(ServiceVisibility::Published).ok().flatten().unwrap();
    (runtime, service)
}

#[path = "codeagent_context_prompt/cache.rs"]
mod cache;
#[path = "codeagent_context_prompt/sections.rs"]
mod sections;
#[path = "codeagent_context_prompt/transform.rs"]
mod transform;
