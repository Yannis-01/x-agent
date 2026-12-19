//! Agent 只提供偏好。保存没有这份偏好时的完整控制项，供适配器在编码前恢复。
//! 与 RequestOverrides 一样，仅在轮询当前模型流时可见。
use core_contracts::{CallContext, ModelRef, RequestId, SessionId};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    CallControls, Chunk, ChunkStream, EffortValue, ThinkingConfig,
};
use std::sync::{Arc, Mutex};

tokio::task_local! {
    static PREFERENCE: Option<Arc<AgentPreference>>;
}

#[derive(Clone)]
pub(crate) struct Decision {
    pub requested: EffortValue,
    pub effective: Option<EffortValue>,
    pub thinking: Option<ThinkingConfig>,
    pub temperature: Option<f64>,
    pub reason: Option<&'static str>,
}

impl Decision {
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "control":"effort_value", "source":"agent_definition",
            "requested":self.requested, "effective":self.effective,
            "enable_thinking":self.thinking.map(|t|t != ThinkingConfig::Disabled),
            "reason":self.reason,
        })
    }
}

#[derive(Default)]
struct State {
    sent: u32,
    limit: u32,
    fallback: bool,
    visible: bool,
    decision: Option<Decision>,
    notices: Vec<Decision>,
}

pub(crate) struct AgentPreference {
    pub baseline: CallControls,
    pub requested: EffortValue,
    pub model: ModelRef,
    pub revision: Option<[u8; 32]>,
    request: RequestId,
    session: Option<SessionId>,
    state: Mutex<State>,
}

impl AgentPreference {
    pub fn apply(
        context: &CallContext,
        model: &ModelRef,
        revision: Option<[u8; 32]>,
        controls: &mut CallControls,
        explicit_thinking: Option<ThinkingConfig>,
        requested: EffortValue,
    ) -> Arc<Self> {
        let baseline = controls.clone();
        if explicit_thinking.is_none() && controls.thinking == Some(ThinkingConfig::Disabled) {
            controls.thinking = None;
        }
        controls.effort_value = Some(requested.clone());
        Arc::new(Self {
            baseline,
            requested,
            revision,
            model: model.clone(),
            request: context.request_id.clone(),
            session: context.session_id.clone(),
            state: Mutex::default(),
        })
    }

    pub fn current() -> Option<Arc<Self>> {
        PREFERENCE.try_with(Clone::clone).ok().flatten()
    }

    pub fn matching(context: &CallContext, model: &str) -> Option<Arc<Self>> {
        Self::current().filter(|p| {
            p.request == context.request_id
                && p.session == context.session_id
                && p.model.model_id == model
        })
    }

    pub fn record(&self, controls: &CallControls, reason: Option<&'static str>) {
        let decision = Decision {
            requested: self.requested.clone(),
            effective: controls.effort_value.clone(),
            thinking: controls.thinking,
            temperature: controls.temperature,
            reason,
        };
        let mut state = self.state.lock().unwrap();
        if reason.is_some() && state.decision.as_ref().and_then(|d| d.reason) != reason {
            state.notices.push(decision.clone());
        }
        state.decision = Some(decision);
    }

    pub fn decision(&self) -> Option<Decision> {
        self.state.lock().unwrap().decision.clone()
    }

    /// 记录适配器补全模型默认值之后的参数，不保留输入消息或 HTTP 正文。
    pub fn encoded(&self, controls: &CallControls) {
        let mut state = self.state.lock().unwrap();
        if let Some(decision) = &mut state.decision {
            decision.effective = controls.effort_value.clone();
            decision.thinking = controls.thinking;
            decision.temperature = controls.temperature;
            let resolved = decision.clone();
            if let Some(pending) = state.notices.last_mut()
                && pending.reason == resolved.reason
            {
                *pending = resolved;
            }
        }
    }

    pub fn sent(&self, context: &CallContext) {
        let mut state = self.state.lock().unwrap();
        state.sent += 1;
        state.limit = if context.model_single_shot() {
            1
        } else {
            context.model_max_attempts().map_or(1, |n| n.get())
        };
    }

    pub fn can_retry(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.sent == 0 || state.sent < state.limit
    }

    pub fn fallback(&self) -> bool {
        self.state.lock().unwrap().fallback
    }

    pub fn allow_fallback(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.visible || state.fallback || state.sent >= state.limit {
            return false;
        }
        state.fallback = true;
        true
    }

    pub fn mark_visible(&self) {
        self.state.lock().unwrap().visible = true;
    }
}

pub(crate) fn scope_stream(
    policy: Option<Arc<AgentPreference>>,
    mut source: ChunkStream,
) -> ChunkStream {
    if policy.is_none() && AgentPreference::current().is_none() {
        return source;
    }
    Box::pin(async_stream::stream! {
        while let Some(chunk) = PREFERENCE.scope(policy.clone(), source.next()).await {
            if let Some(policy) = &policy {
                let notices = std::mem::take(&mut policy.state.lock().unwrap().notices);
                for decision in notices {
                    yield Chunk::Extension {
                        block_index: None,
                        kind: "control.degraded".into(),
                        payload: decision.json(),
                    };
                }
            }
            yield chunk;
        }
    })
}
