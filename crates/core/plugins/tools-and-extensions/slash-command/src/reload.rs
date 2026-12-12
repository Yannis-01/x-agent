//! 内置命令 `/reload`：重新加载技能、命令、子代理定义、MCP 服务器的连接和
//! 插件，并把每个类型的结果展示给用户。
//!
//! 命令与 `POST /server/reload` 做同样的事：对请求的每个类型派发一次
//! `server.reload.requested`，等待全部订阅者返回，再汇总结果。它直接在进程内
//! 派发事件，不经过 HTTP 接口，因此有两点不同：不与 HTTP 的重载互斥（各个
//! 订阅者自身可以并发执行），也不向 SSE 总线发布 `server.reloaded`（事件总线
//! 属于另一个插件，本插件不能依赖它）。
//!
//! 用法：
//!
//! - `/reload`：重载全部类型。
//! - `/reload skills mcp`：只重载列出的类型，也可以用逗号分隔。
//! - `scope=user`、`scope=project`、`scope=all`（也可以直接写 `user`、`project`、
//!   `all`）指定作用域，默认是 `all`。

use cordis_plugin_sdk::{Context, DispatchError, DispatchMode, EventRouting};
use core_runtime_services::server_lifecycle::{
    ReloadPartResult, ReloadRequested, ReloadScope, ReloadType,
};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandOrigin,
    SlashCommandRegistryBackend, SlashCommandResult,
};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// `/reload` 在注册表里的名称。
pub const RELOAD_COMMAND_NAME: &str = "reload";

/// 一次 `/reload` 调用的参数。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReloadInvocation {
    /// 要重载的类型，按固定顺序排列，没有重复。
    pub types: Vec<ReloadType>,
    /// 重载的作用域。
    pub scope: ReloadScope,
}

impl Default for ReloadInvocation {
    fn default() -> Self {
        Self {
            types: ReloadType::ALL.to_vec(),
            scope: ReloadScope::All,
        }
    }
}

/// 解析 `/reload` 之后的参数。没有给出类型时重载全部类型。
///
/// # Errors
///
/// 出现无法识别的参数或作用域时，返回可以用给用户看的原因。
pub fn parse_reload_arguments(raw_args: &str) -> Result<ReloadInvocation, String> {
    let mut invocation = ReloadInvocation {
        types: Vec::new(),
        scope: ReloadScope::All,
    };
    let separators = |character: char| character.is_whitespace() || character == ',';
    for argument in raw_args
        .split(separators)
        .filter(|argument| !argument.is_empty())
        .map(str::to_ascii_lowercase)
    {
        let scope = match argument.strip_prefix("scope=") {
            Some(scope) => Some(parse_scope(scope)?),
            None => match argument.as_str() {
                "user" => Some(ReloadScope::User),
                "project" => Some(ReloadScope::Project),
                "all" => Some(ReloadScope::All),
                _ => None,
            },
        };
        if let Some(scope) = scope {
            invocation.scope = scope;
            continue;
        }
        let Some(target) = ReloadType::ALL
            .into_iter()
            .find(|target| target.as_str() == argument)
        else {
            let known: Vec<&str> = ReloadType::ALL
                .iter()
                .map(|target| target.as_str())
                .collect();
            return Err(format!(
                "unknown argument {argument:?}; expected one of {} or scope=user|project|all",
                known.join(", ")
            ));
        };
        if !invocation.types.contains(&target) {
            invocation.types.push(target);
        }
    }
    // 只给出了作用域时，对这个作用域重载全部类型。
    if invocation.types.is_empty() {
        invocation.types = ReloadType::ALL.to_vec();
    }
    // 与 HTTP 接口一样，不论书写的顺序如何，都按固定的类型顺序执行。
    invocation.types.sort_by_key(|target| {
        ReloadType::ALL
            .iter()
            .position(|known| known == target)
            .unwrap_or(0)
    });
    Ok(invocation)
}

fn parse_scope(scope: &str) -> Result<ReloadScope, String> {
    match scope {
        "user" => Ok(ReloadScope::User),
        "project" => Ok(ReloadScope::Project),
        "all" => Ok(ReloadScope::All),
        other => Err(format!(
            "unknown scope {other:?}; expected user, project or all"
        )),
    }
}

/// `/reload` 命令的处理程序：派发重载事件，汇总后把结果展示给用户。
pub struct ReloadCommand {
    /// 派发重载事件使用的上下文，在插件激活时取得。
    context: Context,
    /// 串行化 `/reload` 的调用：前一次还没结束时，新的调用立即被拒绝。
    running: tokio::sync::Mutex<()>,
}

impl ReloadCommand {
    /// 用插件激活时取得的上下文创建。
    pub fn new(context: Context) -> Self {
        Self {
            context,
            running: tokio::sync::Mutex::new(()),
        }
    }

    /// 命令在补全列表和可用扩展清单里显示的说明。
    pub fn description() -> &'static str {
        "由用户输入 /reload 执行，结果直接显示给用户，不提交给模型：重新加载技能、命令、\
         子代理定义、MCP 服务器连接和插件。参数可以是要重载的类型（skills、commands、\
         agents、extensions、mcp、plugins），以及作用域 scope=user|project|all；\
         不带参数时重载全部类型"
    }

    /// 执行一次重载，返回展示给用户的文本。
    async fn run(
        &self,
        invocation: &ReloadInvocation,
        directory: Option<&Path>,
    ) -> Result<String, SlashCommandError> {
        if self.running.try_lock().is_err() {
            return Err(SlashCommandError::Failed(
                RELOAD_COMMAND_NAME.to_owned(),
                "a reload is already in progress".to_owned(),
            ));
        }
        let context = self.context.with_event_routing(EventRouting::Broadcast);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        let mut report = Vec::with_capacity(invocation.types.len());
        for target in &invocation.types {
            let request = ReloadRequested {
                reload_id: format!("slash-reload-{timestamp}"),
                scope: invocation.scope,
                target: *target,
                directory: directory.map(Path::to_path_buf),
                workspace: None,
            };
            report.push((*target, dispatch(&context, request).await));
        }
        Ok(render(invocation.scope, &report))
    }
}

/// 派发一次 `server.reload.requested` 并汇总订阅者的结果，规则与 HTTP 接口的
/// 转发层一致：有订阅者时把成功数、失败数相加并拼接错误；没有订阅者时记为
/// 一项失败；订阅者的回调出错时，这种类型整体记为失败。
async fn dispatch(context: &Context, request: ReloadRequested) -> ReloadPartResult {
    let target = request.target;
    let outputs = match context
        .events()
        .dispatch::<ReloadRequested>(DispatchMode::Parallel, request)
    {
        Err(error) => {
            return ReloadPartResult {
                failed: 1,
                errors: vec![error.to_string()],
                ..ReloadPartResult::default()
            };
        }
        Ok(dispatch) => match dispatch.collect().await {
            Ok(outputs) => outputs,
            Err(DispatchError::Callbacks(failures)) => {
                return ReloadPartResult {
                    failed: u64::try_from(failures.len()).unwrap_or(u64::MAX),
                    errors: failures
                        .into_iter()
                        .map(|failure| {
                            format!("reload participant callback failed: {}", failure.error)
                        })
                        .collect(),
                    ..ReloadPartResult::default()
                };
            }
            Err(error) => {
                return ReloadPartResult {
                    failed: 1,
                    errors: vec![error.to_string()],
                    ..ReloadPartResult::default()
                };
            }
        },
    };
    if outputs.is_empty() {
        return ReloadPartResult {
            failed: 1,
            errors: vec![format!(
                "reload participant unavailable: {}",
                target.as_str()
            )],
            ..ReloadPartResult::default()
        };
    }
    let mut result = ReloadPartResult::default();
    for output in outputs {
        result.success = result.success.saturating_add(output.success);
        result.failed = result.failed.saturating_add(output.failed);
        result.errors.extend(output.errors);
    }
    result
}

/// 把各类型的结果写成给用户看的文本。
fn render(scope: ReloadScope, report: &[(ReloadType, ReloadPartResult)]) -> String {
    let failed_types = report
        .iter()
        .filter(|(_, result)| result.failed > 0)
        .count();
    let mut text = if failed_types == 0 {
        format!(
            "已重载 {} 个类型（作用域：{}）。",
            report.len(),
            scope.as_str()
        )
    } else {
        format!(
            "已重载 {} 个类型（作用域：{}），其中 {failed_types} 个类型有失败。",
            report.len(),
            scope.as_str()
        )
    };
    for (target, result) in report {
        text.push_str(&format!("\n- {}：成功 {}", target.as_str(), result.success));
        if result.failed > 0 {
            text.push_str(&format!("，失败 {}", result.failed));
        }
        for error in &result.errors {
            text.push_str(&format!("\n  - {error}"));
        }
    }
    text
}

impl SlashCommandHandler for ReloadCommand {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            let invocation = parse_reload_arguments(raw_args).map_err(|reason| {
                SlashCommandError::InvalidArgument(RELOAD_COMMAND_NAME.to_owned(), reason)
            })?;
            let text = self.run(&invocation, context.directory).await?;
            Ok(SlashCommandResult::Text(text))
        })
    }
}

/// 把内置的 `/reload` 登记到注册表。登记属于注册表自己的代次，随注册表一起
/// 退役。
///
/// # Errors
///
/// 名称不合法，或者已经被别的命令占用时返回错误。
pub fn register(
    registry: &crate::SlashCommandRegistry,
    command: Arc<ReloadCommand>,
) -> Result<(), SlashCommandError> {
    registry
        .register_as(
            RELOAD_COMMAND_NAME,
            ReloadCommand::description(),
            &[],
            SlashCommandOrigin::Other,
            command,
        )
        .map(|_| ())
}
