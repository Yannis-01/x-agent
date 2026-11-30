use super::{ReadyServer, ServerHandle};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum LifecycleEventKind {
    Kill = 0,
    Restart = 1,
    Lost = 2,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSnapshot {
    pub url: String,
    pub base_url: String,
    pub token: String,
    pub config_dir: PathBuf,
    pub pid: u32,
}

impl ServerSnapshot {
    pub(super) fn new(ready: &ReadyServer, config_dir: PathBuf) -> Self {
        Self {
            url: ready.base_url.clone(),
            base_url: ready.base_url.clone(),
            token: ready.token.clone(),
            config_dir,
            pid: ready.pid,
        }
    }
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KillPayload {
    #[serde(flatten)]
    pub server: ServerSnapshot,
    pub error_code: &'static str,
    pub message: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub enum KillReason {
    Health {
        error_type: &'static str,
    }, // "network" | "http" | "unknown"
    ProcessExit {
        code: Option<i32>,
        signal: Option<i32>,
    },
    ProcessError {
        message: String,
        code: Option<i32>,
    },
}

/// 与 TS `buildKillPayload` 对齐：统一构造 KILL payload（含 errorCode/message/detail）。
pub fn build_kill_payload(reason: &KillReason, ctx: &ServerSnapshot) -> KillPayload {
    let detail = match reason {
        KillReason::Health { error_type } => format!(
            "reason=health; errorType={error_type}; failures=3; baseUrl={}; pid={}",
            ctx.base_url, ctx.pid
        ),
        KillReason::ProcessExit { code, signal } => format!(
            "reason=process_exit; exit code={}; signal={}; pid={}",
            code.map_or_else(|| "null".into(), |v| v.to_string()),
            signal.map_or_else(|| "null".into(), |v| v.to_string()),
            ctx.pid
        ),
        KillReason::ProcessError { message, code } => format!(
            "reason=process_error; error: {message}; code={}; pid={}",
            code.map_or_else(|| "null".into(), |v| v.to_string()),
            ctx.pid
        ),
    };
    KillPayload {
        server: ctx.clone(),
        error_code: "server.kill",
        message: "Server\u{8fdb}\u{7a0b}\u{5f02}\u{5e38}\u{7ec8}\u{6b62}",
        detail,
    }
}

#[derive(Clone)]
pub enum LifecycleEvent {
    Kill(KillPayload),
    Restart(ServerHandle),
    Lost { base_url: String },
}

impl LifecycleEvent {
    pub fn kind(&self) -> LifecycleEventKind {
        match self {
            Self::Kill(_) => LifecycleEventKind::Kill,
            Self::Restart(_) => LifecycleEventKind::Restart,
            Self::Lost { .. } => LifecycleEventKind::Lost,
        }
    }
}

pub type EventCallback = Arc<dyn Fn(&LifecycleEvent) + Send + Sync>;
static CALLBACKS: Mutex<Vec<(LifecycleEventKind, EventCallback)>> = Mutex::new(Vec::new());

/// Retains a callback until the same reference is unregistered.
pub fn register_event_cb(kind: LifecycleEventKind, callback: EventCallback) -> EventCallback {
    if let Ok(mut callbacks) = CALLBACKS.lock() {
        callbacks.push((kind, callback.clone()));
    }
    callback
}

pub fn unregister_event_cb(kind: LifecycleEventKind, callback: &EventCallback) {
    if let Ok(mut callbacks) = CALLBACKS.lock() {
        callbacks
            .retain(|(registered, current)| *registered != kind || !Arc::ptr_eq(current, callback));
    }
}

pub(super) fn emit(event: LifecycleEvent) {
    let callbacks: Vec<_> = CALLBACKS
        .lock()
        .map(|registered| {
            registered
                .iter()
                .filter(|(kind, _)| *kind == event.kind())
                .map(|(_, callback)| callback.clone())
                .collect()
        })
        .unwrap_or_default();
    for callback in callbacks {
        let _ = catch_unwind(AssertUnwindSafe(|| callback(&event)));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

pub type Logger = Arc<dyn Fn(LogLevel, &str) + Send + Sync>;
static LOGGER: Mutex<Option<Logger>> = Mutex::new(None);

pub fn set_logger(logger: Option<Logger>) {
    if let Ok(mut current) = LOGGER.lock() {
        *current = logger;
    }
}

pub(super) fn log_instance(local: Option<&Logger>, level: LogLevel, message: &str) {
    let logger = LOGGER.lock().ok().and_then(|current| current.clone());
    for callback in local.into_iter().chain(
        logger
            .as_ref()
            .filter(|global| !local.is_some_and(|local| Arc::ptr_eq(local, global))),
    ) {
        let _ = catch_unwind(AssertUnwindSafe(|| callback(level, message)));
    }
}
