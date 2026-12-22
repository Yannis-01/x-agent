//! Independent business diagnostics. No tracing subscriber, file writer or network.
//! Only compile-time descriptions and explicit identifiers enter this interface.
mod scope;
pub use scope::Scope;

use std::{
    fmt::Display,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

/// Correlation keys. In particular, provider-generated IDs can contain
/// arbitrary text. The receiver consumes them locally to find an existing span.
#[derive(Clone, Default)]
pub struct Keys {
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub turn_id: Option<String>,
    pub call_id: Option<String>,
    pub message_id: Option<String>,
    pub approval_id: Option<String>,
    pub model: bool,
    pub context: bool,
}

pub struct Diagnostic {
    pub level: Level,
    pub description: &'static str,
    pub module: &'static str,
    pub line: u32,
    pub keys: Keys,
    pub measurements: Vec<(&'static str, u64)>,
    pub error_type: Option<&'static str>,
}

// Keep the plugin's 256-byte matching limit. An invalid explicit key remains
// present but cannot match, so it never inherits an unrelated ambient identity.
fn id(value: &str) -> String {
    if value.len() <= 256 {
        value.to_owned()
    } else {
        String::new()
    }
}

macro_rules! ids {
    ($($name:ident),*) => {$(
        pub fn $name(&mut self, value: impl Display) {
            let value = value.to_string();
            self.keys.$name = Some(if value.len() <= 256 {value} else {String::new()});
        }
    )*};
}

impl Diagnostic {
    #[doc(hidden)]
    pub fn new(level: Level, description: &'static str, module: &'static str, line: u32) -> Self {
        Self {
            level,
            description,
            module,
            line,
            keys: Keys::default(),
            measurements: Vec::new(),
            error_type: None,
        }
    }

    ids!(
        session_id,
        run_id,
        turn_id,
        call_id,
        message_id,
        approval_id
    );

    pub fn optional_session_id(&mut self, v: Option<&str>) {
        if let Some(s) = v {
            self.session_id(s);
        }
    }
    pub fn optional_run_id(&mut self, v: Option<&str>) {
        if let Some(s) = v {
            self.run_id(s);
        }
    }
    pub fn optional_turn_id(&mut self, v: Option<&str>) {
        if let Some(s) = v {
            self.turn_id(s);
        }
    }
    pub fn optional_message_id(&mut self, v: Option<&str>) {
        if let Some(s) = v {
            self.message_id(s);
        }
    }
    pub fn optional_call_id(&mut self, v: Option<&str>) {
        if let Some(s) = v {
            self.call_id(s);
        }
    }
    #[doc(hidden)]
    pub fn inherit_scope(&mut self) {
        self.keys.inherit();
    }
    pub fn model(&mut self, value: bool) {
        self.keys.model = value;
    }
    pub fn context(&mut self, value: bool) {
        self.keys.context = value;
    }
    pub fn error_type(&mut self, value: &'static str) {
        self.error_type = Some(value);
    }
    pub fn stream_chunks(&mut self, value: u64) {
        self.measurements
            .push(("codeagent.model.stream_chunks", value));
    }
    pub fn message_count(&mut self, value: usize) {
        self.measurements
            .push(("codeagent.context.message_count", value as u64));
    }
    pub fn retry_number(&mut self, value: u32) {
        self.measurements
            .push(("codeagent.model.retry_number", value.into()));
    }
    pub fn retry_delay_ms(&mut self, value: u64) {
        self.measurements
            .push(("codeagent.model.retry_delay_ms", value));
    }
    pub fn effective_input(&mut self, value: bool) {
        self.measurements
            .push(("codeagent.tool.has_effective_input", u64::from(value)));
    }
    pub fn duration_ms(&mut self, value: u64) {
        self.measurements.push(("codeagent.duration_ms", value));
    }
    pub fn first_token_ms(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.measurements
                .push(("codeagent.model.first_token_ms", value));
        }
    }
    pub fn input_tokens(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.measurements.push(("gen_ai.usage.input_tokens", value));
        }
    }
    pub fn output_tokens(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.measurements
                .push(("gen_ai.usage.output_tokens", value));
        }
    }
    pub fn cache_read(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.measurements
                .push(("gen_ai.usage.cache_read.input_tokens", value));
        }
    }
    pub fn cache_create(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.measurements
                .push(("gen_ai.usage.cache_write.input_tokens", value));
        }
    }
}

type Sink = Arc<dyn Fn(Diagnostic) + Send + Sync>;

static RECEIVERS: RwLock<Vec<Sink>> = RwLock::new(Vec::new());
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Only the process host installs a receiver. Never broadcast diagnostics to
/// multiple runtimes with potentially different endpoints or credentials.
#[must_use]
pub struct Subscription(Sink);

/// The receiver must enqueue synchronously without waiting for network or disk.
pub fn subscribe(sink: impl Fn(Diagnostic) + Send + Sync + 'static) -> Subscription {
    let sink: Sink = Arc::new(sink);
    let mut slots = RECEIVERS.write().unwrap_or_else(|e| e.into_inner());
    slots.push(sink.clone());
    ENABLED.store(slots.len() == 1, Ordering::Release);
    Subscription(sink)
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut slots = RECEIVERS.write().unwrap_or_else(|e| e.into_inner());
        slots.retain(|s| !Arc::ptr_eq(s, &self.0));
        ENABLED.store(slots.len() == 1, Ordering::Release);
    }
}

#[doc(hidden)]
pub fn receiver() -> Option<Sink> {
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    let slots = RECEIVERS.try_read().ok()?;
    match slots.as_slice() {
        [sink] if scope::accepts(sink) => Some(sink.clone()),
        _ => None,
    }
}

/// Emit a standalone diagnostic. The macro evaluates fields only while a receiver
/// is active. The optional form accepts Option<T> and omits missing fields.
#[macro_export]
macro_rules! event {
    ($level:ident, $description:literal $(, $key:ident = $value:expr)* $(,)?) => {{
        if let Some(receiver) = $crate::receiver() {
            let mut event = $crate::Diagnostic::new(
                $crate::Level::$level, $description, module_path!(), line!(),
            );
            $(event.$key($value);)*
            event.inherit_scope();
            receiver(event);
        }
    }};
}
