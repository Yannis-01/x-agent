//! 旁路提问测试用的 `ContextService` 假件：按需给出请求快照并模拟上下文句柄的三种状态。
//!
//! 旁路提问的装配路径是「取会话上下文句柄 → 取请求快照」。句柄由 agentloop 在会话启动时创建，
//! 因此「刚建好、还没跑过一轮」的会话没有句柄，需要经 `create_session_context` 恢复——本假件用
//! [`FakeContext::restorable`] 模拟这条路径，用 [`FakeContext::unregistered`] 模拟查不到的会话。

use std::sync::{Arc, Mutex};

use context_management_contracts::BoxFuture;
use context_management_contracts::QuerySource;
use context_management_contracts::SessionId;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::context::{
    ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData, RequestContext,
    RequestContextOption, ViewError,
};
use context_management_contracts::session::MessageRevision;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, PluginRunContext, ResourceError};
use core_contracts::ModelRef;

/// 一次 `get_request_context` 调用录下的入参（修订、模型、查询来源）。
pub type RequestQueryLog = Arc<Mutex<Vec<(Option<MessageRevision>, ModelRef, String)>>>;

/// 上下文句柄的初始状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HandleState {
    /// 句柄已登记（会话跑过一轮）。
    Open,
    /// 句柄未登记，但 `create_session_context` 能恢复（会话已持久化）。
    Restorable,
    /// 句柄查不到，也无法恢复。
    Absent,
}

/// 假上下文服务。
#[derive(Clone)]
pub struct FakeContext {
    /// 预置的请求快照。
    request: RequestContext,
    /// 句柄初始状态。
    initial: HandleState,
    /// 恢复之后是否已登记句柄。
    opened: Arc<Mutex<bool>>,
    /// 录下的查询来源，用于断言旁路用的是自己的来源标签。
    queries: RequestQueryLog,
}

impl FakeContext {
    /// 会话已跑过一轮：句柄已登记。
    pub fn registered(request: RequestContext, queries: &RequestQueryLog) -> Self {
        Self::new(request, HandleState::Open, queries)
    }

    /// 句柄未登记但可恢复：`create_session_context` 会加载已持久化的会话。
    pub fn restorable(request: RequestContext, queries: &RequestQueryLog) -> Self {
        Self::new(request, HandleState::Restorable, queries)
    }

    /// 句柄查不到也无法恢复（会话不存在）。
    pub fn unregistered(queries: &RequestQueryLog) -> Self {
        Self::new(default_request(), HandleState::Absent, queries)
    }

    fn new(request: RequestContext, initial: HandleState, queries: &RequestQueryLog) -> Self {
        Self {
            request,
            initial,
            opened: Arc::new(Mutex::new(false)),
            queries: Arc::clone(queries),
        }
    }

    /// 当前是否已有句柄。
    fn opened(&self) -> bool {
        self.initial == HandleState::Open || *self.opened.lock().unwrap()
    }

    /// 录下的查询来源列表。
    pub fn query_sources(&self) -> Vec<String> {
        self.queries
            .lock()
            .unwrap()
            .iter()
            .map(|(_, _, source)| source.clone())
            .collect()
    }
}

/// `unregistered` 用的占位快照：不会被读到（句柄始终缺失）。
fn default_request() -> RequestContext {
    RequestContext {
        session_id: SessionId::from("00000000-0000-4000-8000-000000000000"),
        revision: MessageRevision {
            revision_id: "rev-0".to_owned(),
        },
        model: ModelRef {
            provider_id: Some("test".to_owned()),
            model_id: "test-model".to_owned(),
        },
        query_source: QuerySource("main".to_owned()),
        system: Vec::new(),
        messages: Vec::new(),
        tools: Vec::new(),
    }
}

impl ContextApi for FakeContext {
    fn create_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        match self.initial {
            // 恢复路径：加载会话并登记句柄。
            HandleState::Restorable if !self.opened() => {
                *self.opened.lock().unwrap() = true;
                Box::pin(async { Ok(Arc::new(self.clone()) as ContextContext) })
            }
            // 已登记：契约语义是「重复创建报已存在」。
            _ if self.opened() => Box::pin(async { Err(ViewError::SessionAlreadyExists) }),
            // 无法恢复：会话不存在。
            _ => Box::pin(async { Err(ViewError::SessionNotFound) }),
        }
    }

    fn get_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        let handle = self
            .opened()
            .then(|| Arc::new(self.clone()) as ContextContext);
        Box::pin(async move { Ok(handle) })
    }

    fn delete_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { Ok(()) })
    }
}

impl ContextContextApi for FakeContext {
    fn get_request_context<'a>(
        &'a self,
        _: &'a SessionId,
        revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
        _: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        self.queries
            .lock()
            .unwrap()
            .push((revision, model, query_source.0.clone()));
        let request = self.request.clone();
        Box::pin(async move { Ok(request) })
    }

    fn get_usage<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        Box::pin(async { Ok(None) })
    }

    fn analyze_context<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { Err(ViewError::Internal("不支持统计".to_owned())) })
    }

    fn run_context_command<'a>(
        &'a self,
        _: &'a SessionId,
        _: ContextCommandArgs,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { Err(ViewError::Internal("不支持命令".to_owned())) })
    }

    fn set_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { Err(ViewError::Internal("不支持命令".to_owned())) })
    }

    fn append_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { Err(ViewError::Internal("不支持命令".to_owned())) })
    }
}

/// 把假上下文服务发布为当前代次的 `ContextService`。
pub async fn mount_fake_context(root: &Context, context: FakeContext) {
    root.plugin(
        FunctionPlugin::new(
            "test.btw-context",
            |run: PluginRunContext, service: Arc<ContextService>| async move {
                run.provide(service)?;
                Ok::<_, ResourceError>(())
            },
        ),
        ContextService {
            api: Box::new(context),
        },
    )
    .await
    .unwrap();
}
