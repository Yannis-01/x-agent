//! 发布最小上下文服务的测试插件；Runtime 经它获取或创建会话。

use context_management_contracts::context::{
    ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData,
    NormalizedTokenUsage, RequestContext, RequestContextOption, ViewError, service::ContextService,
};
use context_management_contracts::session::MessageRevision;
use context_management_contracts::{BoxFuture, QuerySource, SessionId};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::ModelRef;
use std::{convert::Infallible, io, sync::Arc};

/// 把 [`TestContext`] 作为上下文服务发布。
pub struct TestContextPlugin;

impl Plugin for TestContextPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        ContextService::NAME
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let service = ContextService {
            api: Box::new(TestContext::default()),
        };
        ctx.provide(Arc::new(service)).map_err(io::Error::other)?;
        Ok(())
    }
}

/// 记住已创建的会话；未创建的会话在获取时返回 `None`。
#[derive(Clone, Default)]
struct TestContext {
    created: Arc<std::sync::Mutex<Vec<SessionId>>>,
}

impl ContextApi for TestContext {
    fn get_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async move {
            let created = self.created.lock().expect("created sessions lock");
            Ok(created
                .contains(session_id)
                .then(|| Arc::new(self.clone()) as ContextContext))
        })
    }

    fn create_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async move {
            self.created
                .lock()
                .expect("created sessions lock")
                .push(session_id.clone());
            Ok(Arc::new(self.clone()) as ContextContext)
        })
    }

    fn delete_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async move {
            self.created
                .lock()
                .expect("created sessions lock")
                .retain(|created| created != session_id);
            Ok(())
        })
    }
}

impl ContextContextApi for TestContext {
    /// 返回不含系统提示、消息和工具的请求上下文；本插件只服务于会话的获取与创建。
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
        _: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            Ok(RequestContext {
                session_id: session_id.clone(),
                revision: MessageRevision {
                    revision_id: "current".into(),
                },
                model,
                query_source,
                system: Vec::new(),
                messages: Vec::new(),
                tools: Vec::new(),
            })
        })
    }

    fn get_usage<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        unreachable!()
    }

    fn analyze_context<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }

    fn run_context_command<'a>(
        &'a self,
        _: &'a SessionId,
        _: ContextCommandArgs,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }

    fn set_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }

    fn append_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }
}
