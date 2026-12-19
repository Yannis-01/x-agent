//! 能力属于具体网关适配器。同名模型切换接入、目录或配置后，不复用旧适配器的拒绝记录。
use super::{HttpsModelProtocol, HttpsModelProvider};
use crate::reasoning_policy::AgentPreference;
use model_access_contracts::inference::{EffortValue, RawUpstreamError, ThinkingConfig};
use model_providers_contracts::model_defaults::{RequestOverrides, ThinkingFormat};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

const TTL: Duration = Duration::from_secs(30 * 60);
const MAX_ENTRIES: usize = 64;
const ORDER: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

// 只使用发现接口明确给出的级别，不通过模型名称推测。缺失或格式错误表示没有可用的范围声明。
#[derive(Default)]
pub(super) struct DiscoveredLevels {
    levels: RwLock<HashMap<String, Vec<String>>>,
    generation: Arc<AtomicU64>,
}

impl DiscoveredLevels {
    pub(super) fn refresh(&self, entries: &[super::ModelEntry]) {
        let mut levels = HashMap::new();
        for entry in entries {
            if let Some(values) = entry.supported_reasoning_efforts.as_array()
                && let Some(names) = values
                    .iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            {
                levels.entry(entry.id.clone()).or_insert(names);
            }
        }
        let mut current = self.levels.write().unwrap();
        *current = levels;
        self.generation.fetch_add(1, Ordering::Release);
    }
    pub(super) fn for_model(&self, id: &str) -> Capabilities {
        Capabilities {
            levels: self.levels.read().unwrap().get(id).cloned(),
            generation: self.generation.clone(),
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub(super) struct Capabilities {
    generation: Arc<AtomicU64>,
    levels: Option<Vec<String>>,
    denied: Mutex<VecDeque<Denied>>,
}

struct Denied {
    generation: u64,
    provider: Option<String>,
    revision: Option<[u8; 32]>,
    level: Option<String>,
    at: Instant,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rejection {
    Parameter,
    Value,
}

impl Capabilities {
    fn denied(&self, agent: &AgentPreference, level: &str) -> bool {
        let mut entries = self.denied.lock().unwrap();
        let generation = self.generation.load(Ordering::Acquire);
        entries.retain(|e| e.generation == generation && e.at.elapsed() < TTL);
        entries.iter().any(|e| {
            e.provider == agent.model.provider_id
                && e.revision == agent.revision
                && e.level.as_deref().is_none_or(|v| v == level)
        })
    }

    fn remember(&self, agent: &AgentPreference, rejection: Rejection, level: &str) {
        let mut entries = self.denied.lock().unwrap();
        if entries.len() >= MAX_ENTRIES {
            entries.pop_front();
        }
        entries.push_back(Denied {
            generation: self.generation.load(Ordering::Acquire),
            provider: agent.model.provider_id.clone(),
            revision: agent.revision,
            level: (rejection == Rejection::Value).then(|| level.to_owned()),
            at: Instant::now(),
        });
    }

    fn level<'a>(&'a self, requested: &'a str) -> Option<&'a str> {
        let Some(levels) = &self.levels else {
            return ORDER.contains(&requested).then_some(requested);
        };
        if levels.iter().any(|s| s == requested) {
            return Some(requested);
        }
        let rank = ORDER.iter().position(|v| *v == requested)?;
        ORDER[..rank]
            .iter()
            .rev()
            .copied()
            .find(|v| levels.iter().any(|s| s == v))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Chat,
    DeepSeek,
    Toggle,
    Responses,
    Unknown,
    Unsupported,
}

enum Adaptation<'a> {
    Restore(&'static str),
    Toggle,
    Effort(&'a str),
}

impl HttpsModelProvider {
    fn effort_format(&self) -> Format {
        match self.codec.builtin {
            Some(HttpsModelProtocol::OpenAiResponses) => Format::Responses,
            Some(HttpsModelProtocol::OpenAiChat) => match self
                .defaults
                .thinking_format
                .or_else(|| self.builtin_thinking().map(|v| v.0))
            {
                Some(ThinkingFormat::OpenAi) => Format::Chat,
                Some(ThinkingFormat::DeepSeek) => Format::DeepSeek,
                Some(ThinkingFormat::Qwen) => Format::Toggle,
                None => Format::Unknown,
            },
            None => Format::Unsupported,
        }
    }

    pub(super) fn may_probe_chat_effort(&self) -> bool {
        self.effort_format() == Format::Unknown
    }

    /// 只为本次 Agent 尝试选用 OpenAI 的字段形状。回退、缓存命中和显式请求仍用原适配器。
    pub(super) fn agent_attempt(
        &self,
        agent: &AgentPreference,
    ) -> (Cow<'_, Self>, RequestOverrides) {
        let original = RequestOverrides::current();
        let mut controls = original.controls;
        let mut provider = Cow::Borrowed(self);
        let format = self.effort_format();
        let reason = match self.adapt(agent, format) {
            Adaptation::Restore(reason) => {
                controls = agent.baseline.clone();
                Some(reason)
            }
            Adaptation::Toggle => {
                controls.thinking.get_or_insert(ThinkingConfig::Adaptive);
                controls.effort_value = None;
                Some("effort_to_toggle")
            }
            Adaptation::Effort(level) => {
                if format == Format::Unknown {
                    provider.to_mut().defaults.thinking_format = Some(ThinkingFormat::OpenAi);
                }
                controls.effort_value = Some(EffortValue(level.into()));
                (level != agent.requested.0).then_some("unsupported_effort_level")
            }
        };
        agent.record(&controls, reason);
        (
            provider,
            RequestOverrides::from_call(&controls, original.remaining_context_tokens),
        )
    }

    fn adapt<'a>(&'a self, agent: &'a AgentPreference, format: Format) -> Adaptation<'a> {
        if agent.fallback() {
            return Adaptation::Restore("provider_rejected_parameter");
        }
        match format {
            Format::Unsupported => return Adaptation::Restore("unsupported_thinking_control"),
            Format::Toggle => {
                if self.reasoning.denied(agent, "enabled") {
                    return Adaptation::Restore("cached_unsupported_parameter");
                }
                if !ORDER.contains(&agent.requested.0.as_str())
                    && !agent.requested.0.parse::<u32>().is_ok_and(|v| v > 0)
                {
                    return Adaptation::Restore("unsupported_effort_level");
                }
                return Adaptation::Toggle;
            }
            Format::Chat | Format::Unknown | Format::DeepSeek | Format::Responses => {}
        }
        let Some(level) = self.reasoning.level(&agent.requested.0) else {
            return Adaptation::Restore("unsupported_effort_level");
        };
        if self.reasoning.denied(agent, level)
            || (format == Format::DeepSeek && self.reasoning.denied(agent, "enabled"))
        {
            return Adaptation::Restore("cached_unsupported_parameter");
        }
        Adaptation::Effort(level)
    }

    /// 只归因给本次 Agent 新增或改变的字段。原配置会发送同样参数时，重发不能解决问题。
    pub(super) fn rejected_preference(
        &self,
        agent: &AgentPreference,
        raw: &RawUpstreamError,
    ) -> bool {
        if agent.fallback() || !matches!(raw.status_code, Some(400 | 422)) {
            return false;
        }
        let Some(decision) = agent.decision() else {
            return false;
        };
        if !matches!(
            decision.reason,
            None | Some("effort_to_toggle" | "unsupported_effort_level")
        ) {
            return false;
        }
        let Some((param, rejection)) = raw.body.as_deref().and_then(rejection) else {
            return false;
        };
        let baseline = &agent.baseline;
        let enabled = baseline
            .thinking
            .map(|t| t != ThinkingConfig::Disabled)
            .or_else(|| baseline.effort_value.as_ref().map(|v| v.0 != "none"))
            .or(self.defaults.enable_thinking);
        let original = baseline
            .effort_value
            .as_ref()
            .map(|e| e.0.as_str())
            .or_else(|| self.defaults.reasoning_effort.map(|e| e.as_str()));
        let level = match (self.effort_format(), param) {
            (Format::Toggle, Param::Toggle)
                if decision.reason == Some("effort_to_toggle") && enabled != Some(true) =>
            {
                "enabled"
            }
            (Format::DeepSeek, Param::Thinking) if decision.effective.is_some() => {
                if enabled.is_some() || original.is_some() {
                    return false;
                }
                "enabled"
            }
            (Format::Chat | Format::DeepSeek, Param::Chat)
            | (Format::Responses, Param::Responses) => {
                let Some(level) = decision.effective.as_ref() else {
                    return false;
                };
                if original == Some(level.0.as_str()) {
                    return false;
                }
                &level.0
            }
            _ => return false,
        };
        self.reasoning.remember(agent, rejection, level);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Param {
    Chat,
    Responses,
    Toggle,
    Thinking,
}

// 不能靠自然语言错误信息中的关键词猜测。禁止把鉴权、限流、网络错误当成参数拒绝。
fn rejection(body: &[u8]) -> Option<(Param, Rejection)> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let error = json.get("error").unwrap_or(&json);
    let param = match error.get("param")?.as_str()? {
        "reasoning_effort" => Param::Chat,
        "reasoning.effort" => Param::Responses,
        "enable_thinking" => Param::Toggle,
        "thinking" | "thinking.type" => Param::Thinking,
        _ => return None,
    };
    let kind = match error.get("code")?.as_str()? {
        "unsupported_parameter" | "unknown_parameter" | "unrecognized_parameter" => {
            Rejection::Parameter
        }
        "unsupported_value" | "invalid_value" | "unsupported_parameter_value" => Rejection::Value,
        _ => return None,
    };
    Some((param, kind))
}
