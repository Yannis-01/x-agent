//! 标准 sidecar 事件面：跨生态稳定的事件、阶段、模式与可改写路径。
//!
//! 生态 hook 名（例如 CodeAgent 的 `tool.execute.before`）只出现在各生态
//! Adapter 的 profile 里；这一层只认标准事件面，不认识任何生态的 hook 名。

use crate::protocol::{HookMode, HookPhase};
use serde_json::Value;

pub const PERMISSION_EVENT: &str = "tools/permission";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    Object,
    Array,
    String,
    Boolean,
}

impl RootKind {
    pub(crate) fn accepts(&self, value: &Value) -> bool {
        match self {
            Self::Object => value.is_object(),
            Self::Array => value.is_array(),
            Self::String => value.is_string(),
            Self::Boolean => value.is_boolean(),
        }
    }

    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Array => "array",
            Self::String => "string",
            Self::Boolean => "boolean",
        }
    }
}

/// 一个标准事件的落点：事件名、阶段、执行模式与允许改写的路径。
pub struct StandardEvent {
    pub event: &'static str,
    pub phase: HookPhase,
    pub mode: HookMode,
    pub roots: &'static [(&'static str, RootKind)],
}

/// 标准事件面的全部落点。`event + phase` 唯一确定一个落点。
pub const STANDARD_EVENTS: &[StandardEvent] = &[
    StandardEvent {
        event: "tools/call",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/args", RootKind::Object)],
    },
    StandardEvent {
        event: "tools/call",
        phase: HookPhase::After,
        mode: HookMode::Chain,
        roots: &[("/output", RootKind::Object)],
    },
    StandardEvent {
        event: PERMISSION_EVENT,
        phase: HookPhase::Decide,
        mode: HookMode::Decide,
        roots: &[],
    },
    StandardEvent {
        event: "tools/definition",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/definition", RootKind::Object)],
    },
    StandardEvent {
        event: "commands/definitions",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/commands", RootKind::Array)],
    },
    StandardEvent {
        event: "shell/env",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/env", RootKind::Object)],
    },
    StandardEvent {
        event: "commands/execute",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/parts", RootKind::Array)],
    },
    StandardEvent {
        event: "commands/execute",
        phase: HookPhase::Decide,
        mode: HookMode::Decide,
        roots: &[],
    },
    StandardEvent {
        event: "chat/message",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[
            ("/content", RootKind::Object),
            ("/message", RootKind::Object),
            ("/parts", RootKind::Array),
        ],
    },
    StandardEvent {
        event: "chat/params",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/params", RootKind::Object)],
    },
    StandardEvent {
        event: "chat/headers",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/headers", RootKind::Object)],
    },
    StandardEvent {
        event: "chat/message",
        phase: HookPhase::Transform,
        mode: HookMode::Chain,
        roots: &[("/messages", RootKind::Array)],
    },
    StandardEvent {
        event: "chat/system",
        phase: HookPhase::Transform,
        mode: HookMode::Chain,
        roots: &[("/system", RootKind::Array)],
    },
    StandardEvent {
        event: "session/compact",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/context", RootKind::Array), ("/prompt", RootKind::String)],
    },
    StandardEvent {
        event: "session/info",
        phase: HookPhase::Before,
        mode: HookMode::Chain,
        roots: &[("/info", RootKind::Object)],
    },
    StandardEvent {
        event: "subagent/start",
        phase: HookPhase::Notify,
        mode: HookMode::Notify,
        roots: &[],
    },
    StandardEvent {
        event: "session/compact",
        phase: HookPhase::After,
        mode: HookMode::Chain,
        roots: &[("/enabled", RootKind::Boolean)],
    },
    StandardEvent {
        event: "text/complete",
        phase: HookPhase::After,
        mode: HookMode::Chain,
        roots: &[("/text", RootKind::String)],
    },
    StandardEvent {
        event: "subagent/execute",
        phase: HookPhase::After,
        mode: HookMode::Chain,
        roots: &[("/metadata", RootKind::Object)],
    },
    StandardEvent {
        event: "event/notify",
        phase: HookPhase::Notify,
        mode: HookMode::Notify,
        roots: &[],
    },
];

/// 查标准事件面上的落点。`event + phase` 唯一确定一个落点。
pub fn standard_event(event: &str, phase: HookPhase) -> Option<&'static StandardEvent> {
    STANDARD_EVENTS
        .iter()
        .find(|item| item.event == event && item.phase == phase)
}

/// 标准事件面上某个落点的执行模式。生态 hook 名不在这一层校验范围内。
pub fn standard_mode(event: &str, phase: HookPhase) -> Option<HookMode> {
    standard_event(event, phase).map(|item| item.mode)
}

/// 标准事件面上某个落点允许改写的路径。
pub fn allowed_roots(event: &str, phase: HookPhase) -> &'static [(&'static str, RootKind)] {
    standard_event(event, phase)
        .map(|item| item.roots)
        .unwrap_or(&[])
}
