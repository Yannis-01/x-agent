//! `context` 插件的业务实现：登记会话上下文访问句柄，并组装请求上下文。
//!
//! 句柄就是 `Context` 自身：契约的 `ContextContextApi` 方法以入参 `session_id` 为准，插件不持有
//! 按会话的状态。登记表因此只记录已创建句柄的会话 id，并在读取时按需铸造句柄，避免登记表
//! 与 `Inner` 互相强引用而无法释放。
//!
//! 请求上下文的组装收口三条依赖边（设计 §3.1.6.4 / 树行 29）：消息取自 session、系统提示取自
//! context-prompt、工具清单取自 tools 域的 `ToolCatalogService`。任一侧缺席或失败时按 fail-open
//! 处理并留痕，不静默置空。

mod hooks;
mod report;
mod request;
mod serialize;
mod usage;

pub(crate) use request::adapter_messages;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextPostContextEvent, ContextPreContextEvent,
    ContextPromptService, ContextTokenMeterService,
};
use context_management_contracts::context::{
    Attachment, AttachmentCollectPayload, AttachmentCollectPhase, AttachmentContext,
    AttachmentType, CategoryItem, CategoryOpts, ContextApi, ContextCommandArgs, ContextContext,
    ContextContextApi, ContextData, MessageBreakdown, NormalizedTokenUsage, PostContextDecision,
    PostContextPayload, PreContextDecision, PreContextPayload, PromptOpts, RequestContext,
    SessionWriteError, SystemMessageEdit, TokenCategory, TokenDetails, ViewError,
};
// 静态段的旧字段 `collect_type` 仍是必填字段，只有构造请求上下文时需要这个已被弃用的枚举。
#[allow(deprecated)]
use context_management_contracts::context::context_attachments::CollectType;
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::pending_deps::ToolCatalogService;
use context_management_contracts::pending_deps::ToolsContext;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    CreateSessionParams, Message, MessageBlock, MessageId, MessageKind, MessageRevision,
    MessageRole, MessageView, SessionError,
};
use cordis_plugin_sdk::{Event, EventRouting, PluginRunContext, Service, ServiceLookupError};
use core_contracts::{CancellationToken, ModelRef};

fn service_snapshot<S: Service>(run: &PluginRunContext) -> Result<Arc<S>, ServiceLookupError> {
    let service = run.get::<S>()?;
    Ok(Arc::clone(service.trace(run.context().clone()).original()))
}
use core_contracts::SessionId;

const LOG_TARGET: &str = "codeagent_context";

/// 工具目录缺席只记一次：每个请求都会查目录，逐次记录只会刷屏。
static TOOL_CATALOG_ABSENT_LOGGED: AtomicBool = AtomicBool::new(false);

/// 计量服务缺席只记一次，理由同上。
static METER_ABSENT_LOGGED: AtomicBool = AtomicBool::new(false);

/// 计量服务在场但计量失败只记一次，理由同上。
static METER_ERROR_LOGGED: AtomicBool = AtomicBool::new(false);

/// 按 `session_id` 登记上下文访问句柄，并收口 session 消息、context-prompt 提示词与 hook 决策。
#[derive(Clone)]
pub struct Context {
    inner: Arc<Inner>,
}

struct Inner {
    /// 已创建上下文访问句柄的会话。
    sessions: Mutex<HashSet<SessionId>>,
    session: Arc<SessionService>,
    prompt: Arc<ContextPromptService>,
    run: PluginRunContext,
}

impl Context {
    pub fn new(
        session: Arc<SessionService>,
        prompt: Arc<ContextPromptService>,
        run: PluginRunContext,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                sessions: Mutex::new(HashSet::new()),
                session,
                prompt,
                run,
            }),
        }
    }

    /// `/context` 的按类型明细（`messageBreakdown.toolCallsByType` / `attachmentsByType`）：
    /// HTTP 端点拿不到契约服务之外的口径，只能经本结构体取。
    pub fn breakdown_by_type(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> Result<crate::codeagent::context_token_meter::BreakdownByType, ViewError> {
        let view = self.inner.messages(session_id, None)?;
        Ok(self.inner.breakdown_by_type(&view.messages, model))
    }

    /// 补登记已存在的会话：插件重启后存活会话不会重走 `create_session_context`，
    /// 由会话创建/恢复事件通知本入口重建登记表。
    pub fn register_session(&self, session_id: &SessionId) {
        self.inner.registered().insert(session_id.clone());
    }

    /// 撤销会话的上下文登记：会话关闭后它不再可读，下次使用时经
    /// [`ContextApi::create_session_context`] 恢复。
    pub fn unregister_session(&self, session_id: &SessionId) {
        self.inner.registered().remove(session_id);
    }

    /// 当前代次的上下文访问句柄：`Context` 的无状态克隆。
    fn handle(&self) -> ContextContext {
        Arc::new(self.clone())
    }
}

impl Inner {
    fn registered(&self) -> MutexGuard<'_, HashSet<SessionId>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 读取会话的消息视图，并把会话错误映射为视图错误。
    fn messages(
        &self,
        session_id: &SessionId,
        revision: Option<&MessageRevision>,
    ) -> Result<MessageView, ViewError> {
        self.session
            .api
            .get_session_messages(session_id, revision)
            .map_err(map_session_error)
    }

    /// 计量服务句柄：缺席时记一次 debug 并返回 `None`，相关分类按 0 记录（不做本地粗估）。
    fn meter(&self) -> Option<Arc<ContextTokenMeterService>> {
        match service_snapshot::<ContextTokenMeterService>(&self.run) {
            Ok(meter) => Some(meter),
            Err(error) => {
                // TODO(design): meter provider not implemented——计量服务缺席时相关分类按 0 记录。
                if !METER_ABSENT_LOGGED.swap(true, Ordering::Relaxed) {
                    tracing::debug!(
                        target: LOG_TARGET,
                        error = ?error,
                        "context_token_meter_absent"
                    );
                }
                None
            }
        }
    }

    /// `/context` 的按类型明细：工具按名拆分调用/结果，附件按类型拆分 token。
    ///
    /// 明细服务缺席（未挂计量插件）时返回空明细，不臆造数据。
    fn breakdown_by_type(
        &self,
        messages: &[Message],
        model: &ModelRef,
    ) -> crate::codeagent::context_token_meter::BreakdownByType {
        match service_snapshot::<crate::codeagent::context_token_meter::ContextTokenBreakdownService>(
            &self.run,
        ) {
            Ok(service) => service.breakdown_by_type(model, messages),
            Err(_) => Default::default(),
        }
    }

    /// 工具清单：经 tools 域的目录服务查询；服务缺席记一次 debug 并返回空清单。
    fn tools(&self, session_id: &SessionId) -> ToolsContext {
        let catalog = match service_snapshot::<ToolCatalogService>(&self.run) {
            Ok(catalog) => catalog,
            Err(error) => {
                // TODO(design): tool plugin provider not implemented——工具域未挂载时按空清单组装。
                if !TOOL_CATALOG_ABSENT_LOGGED.swap(true, Ordering::Relaxed) {
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        error = ?error,
                        "tool_catalog_absent"
                    );
                }
                return ToolsContext::default();
            }
        };
        match catalog.api.list_tools(session_id) {
            Ok(tools) => tools,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "tool_catalog_unavailable"
                );
                ToolsContext::default()
            }
        }
    }

    /// 会话当前目录；查询失败记 warn 并留下 `None`，提示词按无 cwd 组装。
    fn cwd(&self, session_id: &SessionId) -> Option<String> {
        match self.session.api.get_cwd(session_id) {
            Ok(path) => Some(path.to_string_lossy().into_owned()),
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "session_cwd_unavailable"
                );
                None
            }
        }
    }

    /// 组装选项：工具清单与模型来自调用方，cwd 取自会话。
    /// 附加工作目录与 MCP 连接清单尚无提供方，先保持空表。
    fn prompt_opts(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        tools: &ToolsContext,
    ) -> PromptOpts {
        // TODO(design): additional_working_directories provider not implemented——工作目录
        // 扩展清单的设备/配置来源尚未接入，先按空表组装。
        // TODO(design): mcp_clients provider not implemented——MCP 连接清单由 extensions-mcp
        // 提供，两侧接口未落地，先按空表组装。
        PromptOpts {
            tools: tools.clone(),
            model: model.clone(),
            additional_working_directories: Vec::new(),
            mcp_clients: Vec::new(),
            cwd: self.cwd(session_id),
        }
    }
}

impl ContextApi for Context {
    fn create_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async move {
            let inner = &self.inner;
            if inner.registered().contains(session_id) {
                return Err(ViewError::SessionAlreadyExists);
            }
            // 会话已存在（仍在会话插件内存里，或已落盘但被回收、进程重启后尚未加载）时恢复它：
            // 新建会给同一份转录再追加一条 init 条目，并且看不到此前已落盘的消息。
            match inner.session.api.open_session(session_id, None).await {
                Ok(_) => {}
                // 会话不存在：交给新建。
                Err(SessionError::NotFound) => {
                    let params = CreateSessionParams {
                        session_id: Some(session_id.clone()),
                        ..Default::default()
                    };
                    inner
                        .session
                        .api
                        .create_session(params)
                        .await
                        .map_err(|error| {
                            // 重复创建是调用方可判定的状态，其余会话错误归为内部错误。
                            match error {
                                SessionError::AlreadyExists => ViewError::SessionAlreadyExists,
                                error => ViewError::Internal(format!("{error:?}")),
                            }
                        })?;
                }
                Err(error) => return Err(ViewError::Internal(format!("{error:?}"))),
            }
            inner.registered().insert(session_id.clone());
            Ok(self.handle())
        })
    }

    fn get_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async move {
            if !self.inner.registered().contains(session_id) {
                return Ok(None);
            }
            // 上下文登记仍在时，底层会话可能已不在内存（例如关闭事件处理之前）。
            // 恢复历史后再交出句柄。
            self.inner
                .run
                .get::<SessionService>()
                .map_err(|error| ViewError::Internal(error.to_string()))?
                .call_async(
                    |session, _| async move { session.api.open_session(session_id, None).await },
                )
                .await
                .map_err(|error| ViewError::Internal(error.to_string()))?
                .map_err(map_session_error)?;
            Ok(Some(self.handle()))
        })
    }

    fn delete_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async move {
            self.inner.registered().remove(session_id);
            // 上下文已释放：提示词分段缓存同样失效，失败只记日志、不回滚删除。
            if let Err(error) = self.inner.prompt.api.invalidate_sections(session_id) {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "prompt_sections_invalidate_failed"
                );
            }
            Ok(())
        })
    }
}

impl ContextContextApi for Context {
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(
            self.inner
                .request_context(session_id, revision, model, query_source),
        )
    }

    fn get_usage<'a>(
        &'a self,
        session_id: &'a SessionId,
        revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        Box::pin(async move {
            let view = self.inner.messages(session_id, revision.as_ref())?;
            // 用量解析属于 context-token-meter：本插件只转发，不做本地提取。
            let usage = match self.inner.meter() {
                Some(meter) => match meter.api.get_last_api_usage(session_id, &view.messages) {
                    Ok(usage) => usage,
                    Err(error) => {
                        log_meter_error("context_usage_unavailable", session_id, error);
                        None
                    }
                },
                None => None,
            };
            Ok(usage)
        })
    }

    fn analyze_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        revision: Option<MessageRevision>,
        model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async move {
            let view = self.inner.messages(session_id, revision.as_ref())?;
            Ok(self
                .inner
                .context_data(session_id, &view.messages, &model)
                .await)
        })
    }

    fn run_context_command<'a>(
        &'a self,
        session_id: &'a SessionId,
        _args: ContextCommandArgs,
        model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        // 命令入口归 context：参数已由 `parse_context_command` 校验，编排复用 analyze_context。
        self.analyze_context(session_id, None, model)
    }
}

/// 会话不存在、修订过期与重复创建各有对应的视图错误，其余会话错误归为内部错误。
fn map_session_error(error: SessionError) -> ViewError {
    match error {
        SessionError::NotFound => ViewError::SessionNotFound,
        SessionError::StaleRevision { .. } => ViewError::InvalidRevision,
        SessionError::AlreadyExists => ViewError::SessionAlreadyExists,
        error => ViewError::Internal(format!("{error:?}")),
    }
}

/// 占总窗口的百分比（向下取整）；窗口未知时为 0。
fn percentage(total_tokens: u64, max_tokens: u64) -> u32 {
    if max_tokens == 0 {
        return 0;
    }
    total_tokens
        .saturating_mul(100)
        .checked_div(max_tokens)
        .unwrap_or(0)
        .min(u64::from(u32::MAX)) as u32
}

/// 消息分项分解的桶数与本文件内的桶下标。
const BREAKDOWN_CLASSES: usize = 5;
const BUCKET_TOOL_CALL: usize = 0;
const BUCKET_TOOL_RESULT: usize = 1;
const BUCKET_ATTACHMENT: usize = 2;
const BUCKET_ASSISTANT: usize = 3;
const BUCKET_USER: usize = 4;

/// 分项计数的消息序列：只统计到最后一条 assistant 消息（其后内容尚未进入下一次请求，
/// 设计 AR-USG-M01）；没有 assistant 消息时序列为空（AR-USG-M06）。
fn counted_sequence(messages: &[Message]) -> &[Message] {
    match messages
        .iter()
        .rposition(|message| message.role == MessageRole::Assistant)
    {
        Some(last) => &messages[..=last],
        None => &[],
    }
}

/// 按块类别拆分消息序列：保持原消息角色与顺序，只把同类块归到各自的桶里。
fn breakdown_subsets(messages: &[Message]) -> [Vec<Message>; BREAKDOWN_CLASSES] {
    let mut subsets: [Vec<Message>; BREAKDOWN_CLASSES] = std::array::from_fn(|_| Vec::new());
    for message in messages {
        let mut buckets: [Vec<MessageBlock>; BREAKDOWN_CLASSES] =
            std::array::from_fn(|_| Vec::new());
        for block in &message.content {
            buckets[block_bucket(block, message.role)].push(block.clone());
        }
        for (bucket, blocks) in buckets.into_iter().enumerate() {
            if blocks.is_empty() {
                continue;
            }
            let mut subset = message.clone();
            subset.content = blocks;
            subsets[bucket].push(subset);
        }
    }
    subsets
}

/// 块归类：工具调用 / 工具结果 / 附件优先，其余按消息角色归到助手或用户。
fn block_bucket(block: &MessageBlock, role: MessageRole) -> usize {
    match block {
        MessageBlock::ToolUse { .. } => BUCKET_TOOL_CALL,
        MessageBlock::ToolResult { .. } => BUCKET_TOOL_RESULT,
        MessageBlock::Attachment(_) => BUCKET_ATTACHMENT,
        _ if role == MessageRole::Assistant => BUCKET_ASSISTANT,
        _ => BUCKET_USER,
    }
}

/// 计量服务在场但计量失败：记一次 debug，调用方按 0 记录。
fn log_meter_error(event: &'static str, session_id: &SessionId, error: impl std::fmt::Debug) {
    if METER_ERROR_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::debug!(
        target: LOG_TARGET,
        session_id = %session_id,
        event,
        error = ?error,
        "context_meter_failed"
    );
}
