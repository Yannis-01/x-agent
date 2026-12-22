//! `session-statusline` 的核心：按需向其他插件取数，组装状态简报，并用它执行状态栏命令。
//!
//! 状态简报（`StatusLineRequest`）是状态栏命令的输入。本组件不持有业务状态，每个字段都来自
//! 另一个插件：服务端取到的值优先，服务端没有来源的字段保留请求体里客户端给出的值。
//! 配置了状态栏命令时，简报写进命令的标准输入，命令的标准输出作为端点的响应返回。
//!
//! | 字段 | 来源 | 取不到时 |
//! |---|---|---|
//! | `model` | 模型选择器的会话当前模型，其次转录里保存的模型，再次初始模型 | 保留请求体的值 |
//! | `permissionMode` | 权限插件的 `SessionPermissionModeQueryService` | 保留请求体的值 |
//! | `sessionName` | 会话查询的标题回退链 | 保留请求体的值 |
//! | `contextWindow` | 计量服务：最近一次 API 用量、有效上下文窗口与当前占用 | 保留请求体的值 |
//! | `exceeds200kTokens` | 最近一次 API 用量的输入与输出合计超过 200000 | 保留请求体的值 |
//! | `vimMode`、`cost`、`addedDirs` | 没有服务端来源：`vimMode` 只有 TUI 知道；`cost` 与
//!   `addedDirs` 由客户端计算/采集后随请求体发送 | 保留请求体的值 |
//!
//! 当前占用取计量服务的统一入口 `get_token`：工具清单来自工具域的 `ToolCatalogService`，它
//! 缺席时按空清单估算，当前占用不含工具定义。工具清单读取随契约改为异步，本组件的用量端口
//! 因此同样异步返回（[`StatuslineUsage::current_usage`]），装配路径上没有阻塞桥：过去用
//! `futures_executor::block_on` 把异步清单压成同步，会在异步运行时的工作线程上硬等。
//!
//! 执行前先判定会话工作目录是否受信任：未受信任时命令不执行（响应按「未执行」返回），与 hooks
//! 在执行用户配置命令之前先确认工作区受信任的做法一致。信任判定取自 `workspace_management` 的
//! `WorkspaceService`（经 [`DirectoryTrust`](crate::codeagent::workspace_trust::DirectoryTrust)
//! 端口使用），它缺席或查询失败时按未受信任处理。
//!
//! `cost` 与 `addedDirs` 不是本组件的缺口：按设计它们由客户端计算/采集后随请求体发送
//! （`function_spec/tui/feature/design/tui_common/statusline/design.md` §4 的
//! `StatusLineRequest` 字段表），内核只把它们原样转给状态栏命令的标准输入。

use super::command::{CommandRequest, StatuslineRunner, response_for};
use super::settings::StatuslineSettings;
use context_management_contracts::BoxFuture;
use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::context_token_meter::{
    ContextWindowLimits, NormalizedTokenUsage,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::Message;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::Context;
use core_contracts::{ModelRef, SessionId};
use core_wire::requests::session::{StatusLineRequest, StatusLineRequestContextWindow};
use core_wire::responses::session::StatusLineResponse;
use permission_contracts::{QuerySessionPermissionMode, SessionPermissionModeQueryService};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::codeagent::model_service;
use crate::codeagent::workspace_trust::{DirectoryTrust, directory_trusted};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_statusline";

/// `exceeds200kTokens` 的阈值：最近一次 API 用量的输入与输出合计超过它即为真。
const EXCEEDS_TOKENS: u64 = 200_000_u64;

/// 简报组装失败的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatuslineError {
    /// 会话不存在。
    NotFound,
}

/// 状态简报需要的用量数据。计量服务是实现方，测试可以用替身。
///
/// 当前占用取异步返回：它要读工具清单，而清单契约（`ToolCatalogApi::list_tools`）本身就是异步
/// 的。端口如实描述这两件事，装配链路就不需要把 Future 压成同步。
pub trait StatuslineUsage: Send + Sync {
    /// 最近一次 API 响应记录的用量；没有有效记录时为 `None`。
    fn last_usage(
        &self,
        session_id: &SessionId,
        messages: &[Message],
    ) -> Option<NormalizedTokenUsage>;

    /// 模型在这个会话下的有效上下文窗口。
    fn window(&self, session_id: &SessionId, model: &ModelRef) -> Option<ContextWindowLimits>;

    /// 当前上下文占用（输入侧 token）。
    fn current_usage<'a>(
        &'a self,
        session_id: &'a SessionId,
        messages: &'a [Message],
        model: &'a ModelRef,
    ) -> BoxFuture<'a, Option<u64>>;
}

/// 以计量服务为用量来源：任何读取失败都按取不到处理，由简报保留请求体的值。
pub struct MeterUsage {
    meter: Arc<ContextTokenMeterService>,
    /// 工具清单服务：缺席时当前占用按空清单估算。
    catalog: Option<Arc<ToolCatalogService>>,
}

impl MeterUsage {
    /// 用计量服务构造；`catalog` 在场时当前占用计入这个会话的工具定义。
    pub fn new(
        meter: Arc<ContextTokenMeterService>,
        catalog: Option<Arc<ToolCatalogService>>,
    ) -> Self {
        Self { meter, catalog }
    }
}

impl StatuslineUsage for MeterUsage {
    fn last_usage(
        &self,
        session_id: &SessionId,
        messages: &[Message],
    ) -> Option<NormalizedTokenUsage> {
        self.meter
            .api
            .get_last_api_usage(session_id, messages)
            .ok()
            .flatten()
    }

    fn window(&self, session_id: &SessionId, model: &ModelRef) -> Option<ContextWindowLimits> {
        self.meter
            .api
            .get_effective_context_window_size(session_id, model)
            .ok()
    }

    fn current_usage<'a>(
        &'a self,
        session_id: &'a SessionId,
        messages: &'a [Message],
        model: &'a ModelRef,
    ) -> BoxFuture<'a, Option<u64>> {
        Box::pin(async move {
            // 工具清单是异步契约：这里正常 await，不在运行时里阻塞线程。
            let tools = tool_list(self.catalog.as_deref(), session_id, model).await;
            // 阈值检查与上下文占用都必须走这个统一入口：API 用量锚点加锚点后追加消息的本地估算。
            self.meter
                .api
                .get_token(session_id, messages, &tools, model, true)
                .ok()
        })
    }
}

/// 当前工具清单：服务在场时异步读取，缺席或读取失败都按空清单处理。
///
/// 单独成函数是为了让「等待清单」这段异步路径可以被直接验证：它必须 `await` 清单 Future，
/// 不能在运行时里同步等待。
async fn tool_list(
    catalog: Option<&ToolCatalogService>,
    session_id: &SessionId,
    model: &ModelRef,
) -> Vec<model_access_contracts::inference::ToolSchema> {
    let Some(catalog) = catalog else {
        return Vec::new();
    };
    catalog
        .api
        .list_tools(session_id, None, model)
        .await
        .unwrap_or_default()
}

/// 状态简报的组装与状态栏命令的执行。
#[derive(Clone)]
pub struct SessionStatusline {
    sessions: Arc<SessionService>,
    /// 根访问视图：模型选择器可能晚于本组件发布，模型在调用时解析。
    root: Context,
    /// 权限模式查询服务；缺席时简报保留请求体的权限模式。
    permission_mode: Option<Arc<SessionPermissionModeQueryService>>,
    /// 用量来源；缺席时简报保留请求体的上下文窗口。
    usage: Option<Arc<dyn StatuslineUsage>>,
    /// `statusLine` 配置的读取入口；缺席时视为没有配置命令。
    settings: Option<Arc<dyn StatuslineSettings>>,
    /// 状态栏命令的执行入口；缺席时命令不执行。
    runner: Option<Arc<dyn StatuslineRunner>>,
    /// 会话工作目录的信任判定；缺席或查询失败按未受信任处理，命令不执行。
    trust: Option<Arc<dyn DirectoryTrust>>,
}

impl SessionStatusline {
    /// 用会话服务与根访问视图建立组件；其余来源按需接入。
    pub fn new(sessions: Arc<SessionService>, root: Context) -> Self {
        Self {
            sessions,
            root,
            permission_mode: None,
            usage: None,
            settings: None,
            runner: None,
            trust: None,
        }
    }

    /// 接入权限模式查询服务。
    pub fn with_permission_mode_query(
        mut self,
        query: Arc<SessionPermissionModeQueryService>,
    ) -> Self {
        self.permission_mode = Some(query);
        self
    }

    /// 接入用量来源。
    pub fn with_usage(mut self, usage: Arc<dyn StatuslineUsage>) -> Self {
        self.usage = Some(usage);
        self
    }

    /// 接入 `statusLine` 配置的读取入口。
    pub fn with_settings(mut self, settings: Arc<dyn StatuslineSettings>) -> Self {
        self.settings = Some(settings);
        self
    }

    /// 接入状态栏命令的执行入口。
    pub fn with_runner(mut self, runner: Arc<dyn StatuslineRunner>) -> Self {
        self.runner = Some(runner);
        self
    }

    /// 接入会话工作目录的信任判定端口；`None` 与不接入同义（按未受信任处理）。
    pub fn with_directory_trust(mut self, trust: Option<Arc<dyn DirectoryTrust>>) -> Self {
        self.trust = trust;
        self
    }

    /// 为会话组装状态简报：服务端取到的值覆盖请求体，其余字段保持请求体的值。
    ///
    /// 会话不存在时返回 [`StatuslineError::NotFound`]。
    pub async fn brief(
        &self,
        session_id: &SessionId,
        request: StatusLineRequest,
    ) -> Result<StatusLineRequest, StatuslineError> {
        self.load(session_id, request).await.map(|(brief, _)| brief)
    }

    /// 端点的完整处理：组装会话的状态简报，并用它在会话的工作目录里执行状态栏命令。
    ///
    /// 会话不存在时返回 [`StatuslineError::NotFound`]。
    pub async fn run(
        &self,
        session_id: &SessionId,
        request: StatusLineRequest,
    ) -> Result<StatusLineResponse, StatuslineError> {
        let (brief, directory) = self.load(session_id, request).await?;
        Ok(self.execute(&directory, brief).await)
    }

    /// 组装状态简报，并带上会话的工作目录。
    async fn load(
        &self,
        session_id: &SessionId,
        request: StatusLineRequest,
    ) -> Result<(StatusLineRequest, PathBuf), StatuslineError> {
        match self.sessions.api.session_exists(session_id).await {
            Ok(true) => {}
            _ => return Err(StatuslineError::NotFound),
        }
        self.sessions
            .api
            .open_session(session_id, None, None)
            .await
            .map_err(|_| StatuslineError::NotFound)?;
        let session = self
            .sessions
            .api
            .get_session(session_id)
            .await
            .map_err(|_| StatuslineError::NotFound)?;
        // 消息读不出来时按空序列处理：简报里的用量字段只是取不到，不是整份简报失败。
        let messages = self
            .sessions
            .api
            .get_session_messages(session_id, None)
            .map(|view| view.messages)
            .unwrap_or_default();
        let mut brief = request;
        if let Some(model) =
            model_service::session_model_or_transcript(&self.root, session_id).await
        {
            brief.model = Some(model.model_id.clone());
            if let Some(usage) = &self.usage {
                fill_context_window(&mut brief, usage.as_ref(), session_id, &messages, &model)
                    .await;
            }
        }
        if let Some(query) = &self.permission_mode
            && let Ok(mode) = query
                .get_session_permission_mode(session_id.to_string())
                .await
        {
            brief.permission_mode = Some(mode);
        }
        brief.session_name = session
            .title
            .filter(|title| !title.trim().is_empty())
            .or(brief.session_name);
        Ok((brief, session.info.directory))
    }

    /// 用状态简报执行 `directory` 下生效的状态栏命令。
    ///
    /// 命令取自 `statusLine` 配置项；没有配置、已被 `disableAllHooks` 停用，或者配置服务与
    /// 子进程执行器不在场时，不启动任何进程。工作目录未受信任时同样不启动：项目级
    /// `.cac/settings.json` 里的命令与目录一样，只有用户信任了这个目录才执行。
    pub async fn execute(&self, directory: &Path, brief: StatusLineRequest) -> StatusLineResponse {
        let unexecuted = StatusLineResponse {
            output: None,
            succeeded: false,
            command: None,
        };
        let (Some(settings), Some(runner)) = (self.settings.as_ref(), self.runner.as_ref()) else {
            return unexecuted;
        };
        let Some(config) = settings.status_line(directory).await else {
            return unexecuted;
        };
        // 判定放在读到配置之后、启动进程之前：没有配置命令时不产生信任查询。
        if !directory_trusted(self.trust.as_deref(), directory).await {
            agent_telemetry::event!(Warn, "session_statusline_command_not_executed");
            tracing::warn!(
                target: LOG_TARGET,
                reason = "untrusted_workspace",
                "session_statusline_command_not_executed"
            );
            return unexecuted;
        }
        let directory = std::path::absolute(directory).unwrap_or_else(|_| directory.to_owned());
        let Ok(stdin) = serde_json::to_vec(&brief) else {
            return unexecuted;
        };
        response_for(
            &config.command,
            runner
                .run(CommandRequest {
                    command: &config.command,
                    cwd: &directory,
                    stdin: &stdin,
                })
                .await,
        )
    }
}

/// 填充上下文窗口用量；窗口、最近一次用量与当前占用任一取不到时保持请求体的值。
async fn fill_context_window(
    brief: &mut StatusLineRequest,
    usage: &dyn StatuslineUsage,
    session_id: &SessionId,
    messages: &[Message],
    model: &ModelRef,
) {
    let Some(window) = usage.window(session_id, model) else {
        return;
    };
    let Some(last) = usage.last_usage(session_id, messages) else {
        return;
    };
    let Some(current) = usage.current_usage(session_id, messages, model).await else {
        return;
    };
    // 提示词规模是模型实际读到的输入：含写入与命中的缓存部分。
    let prompt = last
        .input_tokens
        .saturating_add(last.cache_creation_input_tokens)
        .saturating_add(last.cache_read_input_tokens);
    brief.exceeds200k_tokens = Some(prompt.saturating_add(last.output_tokens) > EXCEEDS_TOKENS);
    let size = window.context_window as f64;
    let used_percentage = (size > 0.0_f64).then(|| current as f64 * 100.0_f64 / size);
    brief.context_window = Some(StatusLineRequestContextWindow {
        total_input_tokens: Some(prompt as f64),
        total_output_tokens: Some(last.output_tokens as f64),
        context_window_size: Some(size),
        current_usage: Some(current as f64),
        used_percentage,
        remaining_percentage: used_percentage.map(|used| 100.0_f64 - used),
        additional_properties: BTreeMap::new(),
    });
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_statusline/tool_list_tests.rs"]
mod tool_list_tests;
