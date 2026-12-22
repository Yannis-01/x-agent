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
mod message_adapter;
mod report;
pub(crate) mod request;
mod serialize;
pub(crate) mod session_usage;
mod tool_phase;
mod tool_result_backfill;
mod usage;
pub(crate) mod usage_store;

pub use message_adapter::{FnMessageAdapter, MessageAdapters};
pub(crate) use request::adapter_messages;
pub(crate) use tool_phase::ToolPhaseTracker;

use context_management_contracts::session::MessageExt;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::context::message_adapter::{
    MessageAdapter, MessageAdapterRegistration,
};
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextPostContextEvent, ContextPreContextEvent,
    ContextPromptService, ContextTokenMeterService,
};
use context_management_contracts::context::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentContext, CategoryItem, ContextApi,
    ContextCommandArgs, ContextContext, ContextContextApi, ContextData, MessageBreakdown,
    NormalizedTokenUsage, PostContextDecision, PostContextPayload, PreContextDecision,
    PreContextPayload, PromptOpts, RequestContext, RequestContextOption, SystemMessageEdit,
    TokenDetails, ViewError,
};
// 静态段的旧字段 `collect_type` 仍是必填字段，只有构造请求上下文时需要这个已被弃用的枚举。
use agent_runtime_contracts::execution_and_scheduling::runtime::AgentIdentity;
use context_management_contracts::QuerySource;
use context_management_contracts::ToolCatalogService;
#[allow(deprecated)]
use context_management_contracts::context::context_attachments::CollectType;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AttachmentMessage, ConversationMessage, CreateSessionParams, Message, MessageBlock, MessageId,
    MessageRevision, MessageView, SessionError,
};
use cordis_plugin_sdk::{Event, PluginRunContext, Service, ServiceLookupError};
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::ToolSchema;

fn service_snapshot<S: Service>(run: &PluginRunContext) -> Result<Arc<S>, ServiceLookupError> {
    let service = run.get::<S>()?;
    Ok(Arc::clone(service.trace(run.context().clone()).original()))
}
use core_contracts::SessionId;

const LOG_TARGET: &str = "codeagent_context";

/// 会话级系统提示词替换链：替换整体取代组装基线，追加段接在基线之后。
///
/// 两项互相独立，都为空时不保留记录。替换链只影响系统提示，不改写已写入会话的历史。
#[derive(Clone, Debug, Default)]
struct SystemPromptOverride {
    /// 替换正文；`None` 表示沿用组装基线。
    system: Option<String>,
    /// 追加正文；`None` 表示不追加。
    append: Option<String>,
}

/// 空白文本与未提供同义，都表示清除该项；正文只去掉首尾空白。
fn prompt_text(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// 会话的公开事实：随 `session.updated` 用量增量信封外层标签带出的目录与父子关系。
///
/// 与旧公开投影闭包维护的登记事实同源（创建/恢复事件载荷），读侧翻译 `info` 时取用；
/// 父子关系形态存序列化取值（与载荷上 `ParentType` 的 serde 形态一致）。
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionPublicFacts {
    /// 会话登记的工作目录。
    pub(crate) directory: String,
    /// 父会话；`None` 是普通主会话。
    pub(crate) parent_session_id: Option<String>,
    /// 父子关系形态的序列化取值；未知时为 `None`。
    pub(crate) parent_type: Option<String>,
}

/// 会话公开事实的登记表：创建/恢复事件登记、会话关闭清除；同一会话以最近一次为准。
#[derive(Default)]
struct SessionPublicFactsIndex(Mutex<HashMap<SessionId, SessionPublicFacts>>);

impl SessionPublicFactsIndex {
    fn register(&self, session_id: &SessionId, facts: SessionPublicFacts) {
        self.with(|table| table.insert(session_id.clone(), facts));
    }

    fn update_directory(&self, session_id: &SessionId, directory: &std::path::Path) {
        let directory = directory.to_string_lossy().into_owned();
        self.with(|table| {
            if let Some(facts) = table.get_mut(session_id) {
                facts.directory = directory;
            }
        });
    }

    fn get(&self, session_id: &SessionId) -> Option<SessionPublicFacts> {
        self.with(|table| table.get(session_id).cloned())
    }

    fn remove(&self, session_id: &SessionId) {
        self.with(|table| table.remove(session_id));
    }

    fn with<R>(&self, read: impl FnOnce(&mut HashMap<SessionId, SessionPublicFacts>) -> R) -> R {
        read(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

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
    /// 会话公开事实（目录、父子关系）：创建/恢复事件登记，会话关闭清除。
    /// 发布 `session.updated` 用量增量时随信封外层标签带出，读侧翻译 `info` 时取用。
    public_facts: SessionPublicFactsIndex,
    /// 会话级系统提示词替换链；登记表与会话登记表同生命周期，释放上下文时一并清除。
    system_prompts: Mutex<HashMap<SessionId, SystemPromptOverride>>,
    /// 模型侧消息适配器：会话消息转成模型消息之后求值，登记方由其他插件负责。
    message_adapters: Arc<MessageAdapters>,
    /// 工具执行阶段的在途调用：由 agent-runtime 的轮次阶段通知维护。
    tool_phase: Arc<ToolPhaseTracker>,
    session: Arc<SessionService>,
    prompt: Arc<ContextPromptService>,
    run: PluginRunContext,
}

impl Context {
    pub(crate) fn new(
        session: Arc<SessionService>,
        prompt: Arc<ContextPromptService>,
        run: PluginRunContext,
        message_adapters: Arc<MessageAdapters>,
        tool_phase: Arc<ToolPhaseTracker>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                sessions: Mutex::new(HashSet::new()),
                public_facts: SessionPublicFactsIndex::default(),
                system_prompts: Mutex::new(HashMap::new()),
                message_adapters,
                tool_phase,
                session,
                prompt,
                run,
            }),
        }
    }

    /// 记录一次工具执行：读取本轮 assistant 消息里的调用标识，登记为在途。
    pub(crate) fn begin_tool_execution(&self, session_id: &SessionId) {
        let ids = self.inner.last_assistant_tool_use_ids(session_id);
        self.inner.tool_phase.begin(session_id, ids);
    }

    /// 工具执行结束或运行收尾：清除该会话的在途登记。
    pub(crate) fn end_tool_execution(&self, session_id: &SessionId) {
        self.inner.tool_phase.end(session_id);
    }

    /// 登记一条模型侧消息适配器：`Message` 转换成 `AdapterMessage` 之后求值。
    ///
    /// 登记按名字覆盖；适配器只改模型侧内容，不改写持久化转录。
    pub fn register_message_adapter(&self, name: String, adapter: Arc<dyn MessageAdapter>) {
        self.inner.message_adapters.register(name, adapter);
    }

    /// 撤销一条消息适配器登记。
    pub fn unregister_message_adapter(&self, name: &str) {
        self.inner.message_adapters.unregister(name);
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

    /// 登记会话公开事实（目录与父子关系）：发布 `session.updated` 用量增量时随信封带出。
    /// 创建/恢复事件的载荷给出这些事实；同一会话重复登记以最近一次为准。
    pub(crate) fn register_public_facts(&self, session_id: &SessionId, facts: SessionPublicFacts) {
        self.inner.public_facts.register(session_id, facts);
    }

    /// 工作目录切换：只更新已登记会话的目录事实，父子关系保持不变。
    pub(crate) fn update_public_directory(
        &self,
        session_id: &SessionId,
        directory: &std::path::Path,
    ) {
        self.inner
            .public_facts
            .update_directory(session_id, directory);
    }

    /// 会话的公开事实；没有登记过时为 `None`（用量增量的 `info` 不带目录）。
    pub(crate) fn public_facts(&self, session_id: &SessionId) -> Option<SessionPublicFacts> {
        self.inner.public_facts.get(session_id)
    }

    /// 撤销会话的上下文登记：会话关闭后它不再可读，下次使用时经
    /// [`ContextApi::create_session_context`] 恢复。
    pub fn unregister_session(&self, session_id: &SessionId) {
        self.inner.registered().remove(session_id);
        self.inner.public_facts.remove(session_id);
        // 系统提示词替换链与工具阶段同样属于会话上下文：关闭或删除时一并清除，避免重开沿用旧值。
        self.inner.clear_system_prompt_override(session_id);
        self.inner.tool_phase.end(session_id);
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

    fn system_prompt_overrides(&self) -> MutexGuard<'_, HashMap<SessionId, SystemPromptOverride>> {
        self.system_prompts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 读取会话的替换链；没有登记项时返回默认（两项皆空）。
    fn system_prompt_override(&self, session_id: &SessionId) -> SystemPromptOverride {
        self.system_prompt_overrides()
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// 改写会话替换链里的一项；改完两项都为空时移除记录，避免登记表留下空壳。
    fn edit_system_prompt_override(
        &self,
        session_id: &SessionId,
        edit: impl FnOnce(&mut SystemPromptOverride),
    ) {
        let mut overrides = self.system_prompt_overrides();
        let entry = overrides.entry(session_id.clone()).or_default();
        edit(entry);
        if entry.system.is_none() && entry.append.is_none() {
            overrides.remove(session_id);
        }
    }

    /// 清除会话的替换链：上下文释放后它不再对任何请求生效。
    fn clear_system_prompt_override(&self, session_id: &SessionId) {
        self.system_prompt_overrides().remove(session_id);
    }

    /// 把替换链应用到组装出的系统提示段：替换整体取代基线，追加段接在末尾。
    fn apply_system_prompt_override(&self, session_id: &SessionId, segments: &mut Vec<String>) {
        let overrides = self.system_prompt_override(session_id);
        if let Some(system) = overrides.system {
            segments.clear();
            segments.push(system);
        }
        if let Some(append) = overrides.append {
            segments.push(append);
        }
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

    /// 最近一条 assistant 回复里的工具调用标识。
    ///
    /// 流式回复的每个内容块各写入一条 assistant 消息，同一回复共享 `head.id`；从最后一条
    /// assistant 消息向前收集同 `head.id` 的连续消息，得到这条回复的全部调用。读取失败或
    /// 没有 assistant 消息时返回空集合。
    fn last_assistant_tool_use_ids(&self, session_id: &SessionId) -> HashSet<String> {
        let Ok(view) = self.messages(session_id, None) else {
            return HashSet::new();
        };
        let Some(last_index) = view
            .messages
            .iter()
            .rposition(|message| matches!(message, Message::Assistant(_)))
        else {
            return HashSet::new();
        };
        let Message::Assistant(last) = &view.messages[last_index] else {
            return HashSet::new();
        };
        let reply_id = &last.head.id;
        let mut ids = HashSet::new();
        for message in view.messages[..=last_index].iter().rev() {
            let Message::Assistant(body) = message else {
                break;
            };
            if &body.head.id != reply_id {
                break;
            }
            for block in &body.content {
                if let MessageBlock::ToolUse { id, .. } = block {
                    ids.insert(id.as_str().to_owned());
                }
            }
        }
        ids
    }

    /// 计量服务句柄：缺席时记一次 debug 并返回 `None`，相关分类按 0 记录（不做本地粗估）。
    fn meter(&self) -> Option<Arc<ContextTokenMeterService>> {
        match service_snapshot::<ContextTokenMeterService>(&self.run) {
            Ok(meter) => Some(meter),
            Err(_) => {
                // 计量服务缺席（未挂本 crate 的 context_token_meter 适配器）：分类按 0 记录并留痕。
                if !METER_ABSENT_LOGGED.swap(true, Ordering::Relaxed) {
                    agent_telemetry::event!(Debug, "context_token_meter_absent");
                    tracing::debug!(
                        target: LOG_TARGET,
                        { "error.type" = "service_unavailable" },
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
    ///
    /// 目录读取是异步的（工具定义变换在派发后返回清单），因此本函数也异步：调用方都已在
    /// 异步装配路径上。
    async fn tools(
        &self,
        session_id: &SessionId,
        agent: Option<&AgentIdentity>,
        model: &ModelRef,
    ) -> Vec<ToolSchema> {
        let catalog = match service_snapshot::<ToolCatalogService>(&self.run) {
            Ok(catalog) => catalog,
            Err(_) => {
                // 工具目录缺席（未挂 tool-runtime）：按空清单组装并记一次 debug。
                if !TOOL_CATALOG_ABSENT_LOGGED.swap(true, Ordering::Relaxed) {
                    agent_telemetry::event!(Debug, "tool_catalog_absent", session_id = &session_id);
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        "error.type" = "service_unavailable",
                        "tool_catalog_absent"
                    );
                }
                return Vec::new();
            }
        };
        match catalog.api.list_tools(session_id, agent, model).await {
            Ok(tools) => tools,
            Err(_) => {
                agent_telemetry::event!(Warn, "tool_catalog_unavailable", session_id = &session_id);
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "tool_catalog",
                    "tool_catalog_unavailable"
                );
                Vec::new()
            }
        }
    }

    /// 会话当前目录；查询失败记 warn 并留下 `None`，提示词按无 cwd 组装。
    fn cwd(&self, session_id: &SessionId) -> Option<String> {
        match self.session.api.get_cwd(session_id) {
            Ok(path) => Some(path.to_string_lossy().into_owned()),
            Err(error) => {
                agent_telemetry::event!(Warn, "session_cwd_unavailable", session_id = &session_id);
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "session_cwd_unavailable"
                );
                None
            }
        }
    }

    /// 组装选项：只给会话与模型；提示词内容由各业务域注册的段落自行取数。
    fn prompt_opts(&self, session_id: &SessionId, model: &ModelRef) -> PromptOpts {
        PromptOpts {
            session_id: session_id.clone(),
            model: model.clone(),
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
            match inner.session.api.open_session(session_id, None, None).await {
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
                .call_async(|session, _| async move {
                    session.api.open_session(session_id, None, None).await
                })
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
            // 系统提示词替换链属于会话上下文：释放上下文时一并清除，避免重新登记时沿用旧提示词。
            self.inner.clear_system_prompt_override(session_id);
            self.inner.tool_phase.end(session_id);
            // 上下文已释放：提示词分段缓存同样失效，失败只记日志、不回滚删除。
            if self
                .inner
                .prompt
                .api
                .invalidate_sections(session_id)
                .is_err()
            {
                agent_telemetry::event!(
                    Warn,
                    "prompt_sections_invalidate_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "prompt_invalidation",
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
        option: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(
            self.inner
                .request_context(session_id, revision, model, query_source, option),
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
                    Err(_) => {
                        log_meter_error("context_usage_unavailable", session_id);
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
            let mut data = self
                .inner
                .context_data(session_id, &view.messages, &model)
                .await;
            // 四类明细的数据源在各自业务域：派发 `post/context/analyze` 让它们回填，
            // 没有订阅方时明细保持基础口径给出的样子。
            self.inner
                .apply_token_details_hook(session_id, &model, &mut data)
                .await;
            Ok(data)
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

    fn set_system_prompt<'a>(
        &'a self,
        session_id: &'a SessionId,
        system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async move {
            // 未登记的会话没有可写入的上下文：调用方需先创建或读取句柄。
            if !self.inner.registered().contains(session_id) {
                return Err(ViewError::SessionNotFound);
            }
            let system = prompt_text(system_prompt);
            self.inner
                .edit_system_prompt_override(session_id, |entry| entry.system = system);
            Ok(())
        })
    }

    fn append_system_prompt<'a>(
        &'a self,
        session_id: &'a SessionId,
        append_system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async move {
            if !self.inner.registered().contains(session_id) {
                return Err(ViewError::SessionNotFound);
            }
            let append = prompt_text(append_system_prompt);
            self.inner
                .edit_system_prompt_override(session_id, |entry| entry.append = append);
            Ok(())
        })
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
        .rposition(|message| matches!(message, Message::Assistant(_)))
    {
        Some(last) => &messages[..=last],
        None => &[],
    }
}

/// 按块类别拆分消息序列：保持原消息类型与顺序，只把同类块归到各自的桶里。附件与扩展消息整体
/// 归入附件桶；两个边界不参与分项。
fn breakdown_subsets(messages: &[Message]) -> [Vec<Message>; BREAKDOWN_CLASSES] {
    let mut subsets: [Vec<Message>; BREAKDOWN_CLASSES] = std::array::from_fn(|_| Vec::new());
    for message in messages {
        if matches!(message, Message::Attachment(_) | Message::Extension(_)) {
            subsets[BUCKET_ATTACHMENT].push(message.clone());
            continue;
        }
        let Some(body) = message.conversation() else {
            continue;
        };
        let is_assistant = matches!(message, Message::Assistant(_));
        let mut buckets: [Vec<MessageBlock>; BREAKDOWN_CLASSES] =
            std::array::from_fn(|_| Vec::new());
        for block in &body.content {
            buckets[block_bucket(block, is_assistant)].push(block.clone());
        }
        for (bucket, blocks) in buckets.into_iter().enumerate() {
            if blocks.is_empty() {
                continue;
            }
            let mut subset = message.clone();
            if let Some(body) = subset.conversation_mut() {
                body.content = blocks;
            }
            subsets[bucket].push(subset);
        }
    }
    subsets
}

/// 块归类：工具调用 / 工具结果优先，其余按消息类型归到助手或用户。
fn block_bucket(block: &MessageBlock, is_assistant: bool) -> usize {
    match block {
        MessageBlock::ToolUse { .. } => BUCKET_TOOL_CALL,
        MessageBlock::ToolResult { .. } => BUCKET_TOOL_RESULT,
        _ if is_assistant => BUCKET_ASSISTANT,
        _ => BUCKET_USER,
    }
}

/// 计量服务在场但计量失败：记一次 debug，调用方按 0 记录。
fn log_meter_error(event: &'static str, session_id: &SessionId) {
    if METER_ERROR_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    agent_telemetry::event!(Debug, "context_meter_failed", session_id = &session_id);
    tracing::debug!(
        target: LOG_TARGET,
        session_id = %session_id,
        event,
        "error.type" = "meter",
        "context_meter_failed"
    );
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context/public_facts.rs"]
mod public_facts_tests;
