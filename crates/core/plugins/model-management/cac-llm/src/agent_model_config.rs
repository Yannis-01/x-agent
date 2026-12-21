//! Agent 配置只在本次运行内生效。提交进入 Loop 后才有可供推理请求匹配的运行标识。

use crate::output_recovery::OutputRecovery;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentPresenter, AgentPresenterEffort, RunId, SubmissionId,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::AgentLoopStart;
use core_contracts::{CallContext, SessionId};
use core_runtime_services::llm::SessionModelFallback;
use model_access_contracts::inference::{
    CallControls, EffortValue, ModelTargetOptions, ThinkingConfig,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub(crate) struct AgentModelConfig {
    pub(crate) recovery: Option<Arc<OutputRecovery>>,
    target: Option<ModelTargetOptions>,
    effort: Option<EffortValue>,
}

impl AgentModelConfig {
    fn from_presenter(presenter: &AgentPresenter) -> Self {
        let model = presenter.model.as_ref();
        let target = model.map(|model| ModelTargetOptions {
            route: (!model.provider.is_empty()).then(|| model.provider.clone()),
            model_id: Some(model.model.clone()),
        });
        // inherit 时没有 ModelRef。旧调用方也可能只在 ModelRef 上设置推理强度。
        let effort = presenter
            .effort
            .as_ref()
            .map(|effort| match effort {
                AgentPresenterEffort::Name(name) => name.clone(),
                AgentPresenterEffort::Level(level) => level.to_string(),
            })
            .or_else(|| model?.reasoning_effort.clone())
            .map(EffortValue);
        Self {
            target,
            effort,
            recovery: Some(Arc::default()),
        }
    }

    /// 来源必须在合并目录默认值前确定，不能通过比较两个 effort 字符串推断。
    pub(crate) fn preference(&self, explicit: &CallControls) -> Option<EffortValue> {
        if explicit.effort_value.is_some() || explicit.thinking == Some(ThinkingConfig::Disabled) {
            return None;
        }
        self.effort.clone()
    }

    /// 显式模型或路由约束优先。空目标与省略目标一样，沿用 Agent 或会话的选模。
    pub(crate) fn resolve_target(
        self,
        explicit: Option<ModelTargetOptions>,
    ) -> Option<ModelTargetOptions> {
        explicit
            .filter(|t| t.route.is_some() || t.model_id.is_some())
            .or(self.target)
    }
}

struct Entry {
    identity: AgentIdentity,
    config: AgentModelConfig,
}

#[derive(Default)]
struct State {
    pending: HashMap<(SessionId, SubmissionId), Entry>,
    active: HashMap<(SessionId, RunId), Entry>,
}

#[derive(Default)]
pub(crate) struct AgentModelConfigs(Mutex<State>);

impl AgentModelConfigs {
    pub(crate) fn start(&self, start: &AgentLoopStart) {
        let agent = &start.agent_context;
        if agent.identity.session_id != start.session_id {
            return;
        }
        // 继承会话默认模型的 Agent 也需要为本次运行隔离续写预算。
        let config = AgentModelConfig::from_presenter(&agent.presenter);
        self.0.lock().unwrap().pending.insert(
            (start.session_id.clone(), start.submission_id.clone()),
            Entry {
                identity: agent.identity.clone(),
                config,
            },
        );
    }

    pub(crate) fn activate(&self, session: &SessionId, submission: &SubmissionId, run: &RunId) {
        let mut state = self.0.lock().unwrap();
        if let Some(entry) = state.pending.remove(&(session.clone(), submission.clone())) {
            state.active.insert((session.clone(), run.clone()), entry);
        }
    }

    pub(crate) fn for_call(&self, context: &CallContext) -> Option<AgentModelConfig> {
        // 只有 Runtime 绑定的当前会话、请求、主体和工作区才能读取。禁止仅凭会话套用配置。
        SessionModelFallback::for_call(context)?;
        let session = context.session_id.as_ref()?;
        // 当前 Agent Runtime 的 llm_request_invoke::call_context 将 RunId 原样写入 TraceId。
        // 仅在没有显式 RunId 时兼容该路径，不从 RequestId 解析或猜测运行标识。
        let run = context
            .run_id
            .as_deref()
            .unwrap_or(context.trace_id.as_str());
        self.active(session, &RunId::new(run))
    }

    pub(crate) fn active(&self, session: &SessionId, run: &RunId) -> Option<AgentModelConfig> {
        self.0
            .lock()
            .unwrap()
            .active
            .get(&(session.clone(), run.clone()))
            .map(|entry| entry.config.clone())
    }

    pub(crate) fn complete(&self, identity: &AgentIdentity, run: &RunId) {
        let mut state = self.0.lock().unwrap();
        let key = (identity.session_id.clone(), run.clone());
        if state
            .active
            .get(&key)
            .is_some_and(|entry| entry.identity == *identity)
        {
            state.active.remove(&key);
        } else {
            // 同一实例的 worker 串行运行。若在 loop.prompt 之前取消，只有待关联的提交。
            state.pending.retain(|_, entry| entry.identity != *identity);
        }
    }

    pub(crate) fn dispose(&self, identity: &AgentIdentity) {
        let mut state = self.0.lock().unwrap();
        state.pending.retain(|_, entry| entry.identity != *identity);
        state.active.retain(|_, entry| entry.identity != *identity);
    }

    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap() = State::default();
    }
}
