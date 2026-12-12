//! 任务 hook 管线的共享契约：tool-task-list 在“创建后上报前 / 完成提交前”调用，
//! 由 hook-management 实现并发布 [`TaskHooksService`]，把 blocking 裁决带回工具。
//! 无 hook 服务时工具照常工作、无人能阻断。
use crate::TaskRecord;
use cordis_plugin_sdk::Service;
use std::{future::Future, pin::Pin, sync::Arc};

/// 一次 hook 管线收集到的阻断错误。
#[derive(Clone, Debug, Default)]
pub struct HookOutcome {
    /// 非空即否决本次创建/完成。
    pub blocking_errors: Vec<String>,
}

/// 一次 hook 管线运行的将来。
pub type HookFuture<'a> = Pin<Box<dyn Future<Output = HookOutcome> + Send + 'a>>;

/// 运行 `TaskCreated` / `TaskCompleted` hook 管线；实现须跑完再返回，工具拿最终裁决。
pub trait TaskHooks: Send + Sync {
    /// 任务创建后、上报工具结果前。
    fn created<'a>(
        &'a self,
        session: &'a str,
        task: &'a TaskRecord,
        agent: Option<&'a str>,
    ) -> HookFuture<'a>;
    /// 完成状态提交前。
    fn completed<'a>(
        &'a self,
        session: &'a str,
        task: &'a TaskRecord,
        agent: Option<&'a str>,
    ) -> HookFuture<'a>;
}

/// [`TaskHooks`] 的服务槽，由 hook-management 发布。
pub struct TaskHooksService(pub Arc<dyn TaskHooks>);

impl Service for TaskHooksService {
    const NAME: &'static str = "codeagent.tasks.hooks";
}

impl TaskHooksService {
    /// 包装 hook-management 的桥接实现。
    pub fn new(hooks: Arc<dyn TaskHooks>) -> Self {
        Self(hooks)
    }
}

impl TaskHooks for TaskHooksService {
    fn created<'a>(
        &'a self,
        session: &'a str,
        task: &'a TaskRecord,
        agent: Option<&'a str>,
    ) -> HookFuture<'a> {
        self.0.created(session, task, agent)
    }
    fn completed<'a>(
        &'a self,
        session: &'a str,
        task: &'a TaskRecord,
        agent: Option<&'a str>,
    ) -> HookFuture<'a> {
        self.0.completed(session, task, agent)
    }
}
