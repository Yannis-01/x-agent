//! Framework logger facades, structured records and lifecycle-owned exporters.
//! Formatting/color rules adapted from Cordis (Shigma, MIT); see THIRD_PARTY_NOTICES.md.
use crate::{Context, EffectHandle, GenerationClosed, LogLevel, ObservationHub, Service};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

thread_local! { static EXPORT_PATH: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) }; }
struct ExportGuard;
impl Drop for ExportGuard {
    fn drop(&mut self) {
        EXPORT_PATH.with(|path| {
            path.borrow_mut().pop();
        });
    }
}

/// Cordis exporter thresholds: larger values include more categories.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum LoggerLevel {
    Error = 0,
    #[default]
    Info = 1,
    Warn = 2,
    Debug = 3,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LogValue {
    Text(String),
    Integer(i64),
    Number(f64),
    Bool(bool),
    Json(String),
    Error(String),
    Null,
    Undefined,
}
impl From<&str> for LogValue {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}
impl From<String> for LogValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl From<i64> for LogValue {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}
impl From<i32> for LogValue {
    fn from(value: i32) -> Self {
        Self::Integer(value.into())
    }
}
impl From<f64> for LogValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}
impl From<bool> for LogValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

#[derive(Clone, Debug)]
pub struct LogRecord {
    pub sequence: u64,
    pub timestamp_ms: u128,
    pub name: Arc<str>,
    pub level: LoggerLevel,
    pub args: Arc<[LogValue]>,
    /// Identity only: log buffers must not retain a Fiber or its Runtime.
    pub fiber_id: Option<crate::FiberId>,
}

pub type LogFormatter = dyn Fn(&LogValue, &LogRecord) -> String + Send + Sync;
type Export = dyn Fn(&LogRecord) + Send + Sync;

#[derive(Clone)]
pub struct LogExporterOptions {
    pub colors: u8,
    pub max_length: usize,
    pub levels: BTreeMap<String, LoggerLevel>,
    pub formatters: BTreeMap<char, Arc<LogFormatter>>,
}
impl Default for LogExporterOptions {
    fn default() -> Self {
        Self {
            colors: 0,
            max_length: 10240,
            levels: BTreeMap::new(),
            formatters: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LoggerConfig {
    pub name: Option<Arc<str>>,
    pub level: Option<LoggerLevel>,
}

struct Exporter {
    options: LogExporterOptions,
    export: Arc<Export>,
    readers: Arc<crate::service::PublicationReaders>,
    owner: Option<(Weak<crate::effect::Generation>, crate::FiberId)>,
}
struct Buffer {
    capacity: usize,
    records: VecDeque<Arc<LogRecord>>,
}
pub(crate) struct LoggerState {
    sequence: AtomicU64,
    next_exporter: AtomicU64,
    exporters: Mutex<BTreeMap<u64, Arc<Exporter>>>,
    buffer: Mutex<Buffer>,
    failed_exports: AtomicU64,
    observations: ObservationHub,
}
impl LoggerState {
    pub(crate) fn new(observations: ObservationHub) -> Arc<Self> {
        Arc::new(Self {
            sequence: AtomicU64::new(0),
            next_exporter: AtomicU64::new(1),
            exporters: Mutex::new(BTreeMap::new()),
            buffer: Mutex::new(Buffer {
                capacity: 1000,
                records: VecDeque::new(),
            }),
            failed_exports: AtomicU64::new(0),
            observations,
        })
    }
}

#[derive(Clone)]
pub struct LoggerService {
    context: Option<Context>,
    state: Arc<LoggerState>,
}
impl Service for LoggerService {
    const NAME: &'static str = "logger";
}

impl crate::InterceptedService for LoggerService {
    type Config = LoggerConfig;
    type Intercept = LoggerConfig;
    fn merge(config: &mut LoggerConfig, layer: &LoggerConfig) {
        if layer.name.is_some() {
            config.name = layer.name.clone();
        }
        if layer.level.is_some() {
            config.level = layer.level;
        }
    }
}

impl Context {
    pub fn logger_service(&self) -> LoggerService {
        LoggerService {
            context: Some(self.clone()),
            state: self.inner.loggers.clone(),
        }
    }
    pub fn logger(&self) -> Logger {
        self.logger_service().resolve(None)
    }
    pub fn named_logger(&self, name: impl Into<Arc<str>>) -> Logger {
        self.logger_service().resolve(Some(name.into()))
    }
}

impl LoggerService {
    pub(crate) fn builtin(state: Arc<LoggerState>) -> Self {
        Self {
            context: None,
            state,
        }
    }
    fn resolve(&self, name: Option<Arc<str>>) -> Logger {
        self.resolve_for(self.context.as_ref(), name)
    }
    fn resolve_for(&self, context: Option<&Context>, name: Option<Arc<str>>) -> Logger {
        let mut config = LoggerConfig::default();
        for layer in context
            .map(|context| context.intercepts::<Self, LoggerConfig>())
            .unwrap_or_default()
        {
            <Self as crate::InterceptedService>::merge(&mut config, &layer);
        }
        let fiber = context.and_then(Context::fiber);
        let default_name = fiber.as_ref().map_or_else(
            || String::from("root"),
            |fiber| hyphenate(&fiber.state().plugin_name),
        );
        Logger {
            state: self.state.clone(),
            name: name.or(config.name).unwrap_or_else(|| default_name.into()),
            level: config.level,
            fiber_id: fiber.map(|fiber| fiber.id()),
        }
    }

    pub fn named(&self, name: impl Into<Arc<str>>) -> Logger {
        self.resolve(Some(name.into()))
    }
    pub fn buffer(&self) -> Vec<Arc<LogRecord>> {
        self.state
            .buffer
            .lock()
            .expect("log buffer")
            .records
            .iter()
            .cloned()
            .collect()
    }
    pub fn set_buffer_size(&self, capacity: usize) {
        let mut buffer = self.state.buffer.lock().expect("log buffer");
        buffer.capacity = capacity;
        while buffer.records.len() > capacity {
            buffer.records.pop_front();
        }
    }
    pub fn failed_exports(&self) -> u64 {
        self.state.failed_exports.load(Ordering::Relaxed)
    }
    pub fn exporter<F>(&self, options: LogExporterOptions, export: F) -> LogSubscription
    where
        F: Fn(&LogRecord) + Send + Sync + 'static,
    {
        self.exporter_owned(options, Arc::new(export), None)
    }
    fn exporter_owned(
        &self,
        options: LogExporterOptions,
        export: Arc<Export>,
        owner: Option<(Weak<crate::effect::Generation>, crate::FiberId)>,
    ) -> LogSubscription {
        let state = &self.state;
        let readers = Arc::new(crate::service::PublicationReaders::default());
        let id = state
            .next_exporter
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("exporter identity exhausted");
        state.exporters.lock().expect("log exporters").insert(
            id,
            Arc::new(Exporter {
                options,
                export,
                readers: readers.clone(),
                owner,
            }),
        );
        LogSubscription {
            state: Arc::downgrade(state),
            id,
            readers,
        }
    }
}

impl crate::InvocableService for LoggerService {
    type Args = Option<Arc<str>>;
    type Output = Logger;
    async fn invoke(&self, caller: Context, name: Self::Args) -> Logger {
        self.resolve_for(Some(&caller), name)
    }
}

pub struct LogSubscription {
    state: Weak<LoggerState>,
    id: u64,
    readers: Arc<crate::service::PublicationReaders>,
}
impl LogSubscription {
    pub fn unsubscribe(&self) -> bool {
        self.readers.close();
        let removed = self.state.upgrade().and_then(|state| {
            state
                .exporters
                .lock()
                .expect("log exporters")
                .remove(&self.id)
        });
        removed.is_some()
    }
}

#[derive(Clone)]
pub struct Logger {
    state: Arc<LoggerState>,
    pub name: Arc<str>,
    pub level: Option<LoggerLevel>,
    pub fiber_id: Option<crate::FiberId>,
}

impl Logger {
    pub fn error(&self, value: impl Into<LogValue>) {
        self.log(LoggerLevel::Error, value, []);
    }
    pub fn info(&self, value: impl Into<LogValue>) {
        self.log(LoggerLevel::Info, value, []);
    }
    pub fn warn(&self, value: impl Into<LogValue>) {
        self.log(LoggerLevel::Warn, value, []);
    }
    pub fn debug(&self, value: impl Into<LogValue>) {
        self.log(LoggerLevel::Debug, value, []);
    }

    pub fn log(
        &self,
        level: LoggerLevel,
        value: impl Into<LogValue>,
        args: impl IntoIterator<Item = LogValue>,
    ) {
        let identity = Arc::as_ptr(&self.state) as usize;
        if EXPORT_PATH.with(|path| path.borrow().contains(&identity)) {
            return;
        }
        EXPORT_PATH.with(|path| path.borrow_mut().push(identity));
        let _guard = ExportGuard;
        let sequence = self
            .state
            .sequence
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .expect("log sequence exhausted")
            + 1;
        let record = Arc::new(LogRecord {
            sequence,
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            name: self.name.clone(),
            level,
            args: std::iter::once(value.into()).chain(args).collect(),
            fiber_id: self.fiber_id,
        });
        if level <= self.level.unwrap_or_default() {
            let mut buffer = self.state.buffer.lock().expect("log buffer");
            if buffer.capacity > 0 {
                buffer.records.push_back(record.clone());
                while buffer.records.len() > buffer.capacity {
                    buffer.records.pop_front();
                }
            }
        }
        let exporters: Vec<_> = self
            .state
            .exporters
            .lock()
            .expect("log exporters")
            .values()
            .cloned()
            .collect();
        for exporter in exporters {
            let target = exporter
                .options
                .levels
                .get(&*self.name)
                .or_else(|| exporter.options.levels.get("default"))
                .copied()
                .or(self.level)
                .unwrap_or_default();
            if level > target {
                continue;
            }
            let admitted = match &exporter.owner {
                Some((generation, _)) => generation
                    .upgrade()
                    .and_then(|generation| generation.with_open(|| exporter.readers.pin()).ok())
                    .and_then(Result::ok),
                None => exporter.readers.pin().ok(),
            };
            let Some(pin) = admitted else {
                continue;
            };
            if crate::panic_boundary::run(|| {
                pin.invoke(|| match &exporter.owner {
                    Some((_, owner)) => {
                        crate::lifecycle::in_fiber_sync(*owner, || (exporter.export)(&record))
                    }
                    None => (exporter.export)(&record),
                })
            })
            .is_err()
            {
                self.state.failed_exports.fetch_add(1, Ordering::Relaxed);
            }
        }
        let level = match level {
            LoggerLevel::Error => LogLevel::Error,
            LoggerLevel::Info => LogLevel::Info,
            LoggerLevel::Warn => LogLevel::Warn,
            LoggerLevel::Debug => LogLevel::Debug,
        };
        self.state.observations.log(
            level,
            self.name.clone(),
            Self::format(&LogExporterOptions::default(), &record),
        );
    }

    pub fn format(options: &LogExporterOptions, record: &LogRecord) -> String {
        let Some((first, rest)) = record.args.split_first() else {
            return String::new();
        };
        let (initial, mut args) = match first {
            LogValue::Text(value) => (value.clone(), rest.iter()),
            LogValue::Error(_) => (String::from("%s"), record.args.iter()),
            _ => (String::from("%o"), record.args.iter()),
        };
        let mut chars = initial.chars().peekable();
        let mut output = String::new();
        while let Some(character) = chars.next() {
            if character != '%' {
                output.push(character);
                continue;
            }
            let Some(&code) = chars.peek() else {
                output.push('%');
                break;
            };
            if code == '%' {
                output.push('%');
                chars.next();
                continue;
            }
            if !options.formatters.contains_key(&code) && !"sdifoOcC".contains(code) {
                output.push('%');
                continue;
            }
            chars.next();
            let value = args.next().unwrap_or(&LogValue::Undefined);
            let formatted = if let Some(formatter) = options.formatters.get(&code) {
                formatter(value, record)
            } else {
                match code {
                    's' => string(value),
                    'd' | 'i' => number(value).trunc().to_string(),
                    'f' => number(value).to_string(),
                    'o' | 'O' => json(value),
                    'c' => String::new(),
                    'C' => Self::color(
                        options.colors,
                        Self::code(&record.name, options.colors).unwrap_or(0),
                        &string(value),
                        "",
                    ),
                    _ => unreachable!(),
                }
            };
            output.push_str(&formatted);
        }
        for value in args {
            output.push(' ');
            if let Some(formatter) = options
                .formatters
                .get(&'o')
                .filter(|_| matches!(value, LogValue::Json(_)))
            {
                output.push_str(&formatter(value, record));
            } else {
                output.push_str(&string(value));
            }
        }
        output
            .replace("\r\n", "\n")
            .split('\n')
            .map(|line| {
                let mut truncated: String = line.chars().take(options.max_length).collect();
                if line.chars().count() > options.max_length {
                    truncated.push_str("...");
                }
                truncated
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn code(name: &str, colors: u8) -> Option<u8> {
        const C16: &[u8] = &[6, 2, 3, 4, 5, 1];
        const C256: &[u8] = &[
            20, 21, 26, 27, 32, 33, 38, 39, 40, 41, 42, 43, 44, 45, 56, 57, 62, 63, 68, 69, 74, 75,
            76, 77, 78, 79, 80, 81, 92, 93, 98, 99, 112, 113, 129, 134, 135, 148, 149, 160, 161,
            162, 163, 164, 165, 166, 167, 168, 169, 170, 171, 172, 173, 178, 179, 184, 185, 196,
            197, 198, 199, 200, 201, 202, 203, 204, 205, 206, 207, 208, 209, 214, 215, 220, 221,
        ];
        if colors == 0 {
            return None;
        }
        let hash = name.encode_utf16().fold(0_i32, |hash, value| {
            hash.wrapping_mul(7)
                .wrapping_add(i32::from(value))
                .wrapping_add(13)
        });
        let palette = if colors >= 2 { C256 } else { C16 };
        Some(palette[hash.unsigned_abs() as usize % palette.len()])
    }
    pub fn color(colors: u8, code: u8, value: &str, decoration: &str) -> String {
        if colors == 0 {
            return value.into();
        }
        let code = if code < 8 {
            code.to_string()
        } else {
            format!("8;5;{code}")
        };
        format!(
            "\u{1b}[3{code}{}m{value}\u{1b}[0m",
            if colors >= 2 { decoration } else { "" }
        )
    }
}

impl crate::PluginRunContext {
    pub fn log_exporter<F>(
        &self,
        options: LogExporterOptions,
        export: F,
    ) -> Result<EffectHandle, GenerationClosed>
    where
        F: Fn(&LogRecord) + Send + Sync + 'static,
    {
        let holder = Arc::new(Mutex::new(None::<LogSubscription>));
        let cleanup = holder.clone();
        let resources = Arc::downgrade(&self.resources);
        let effect = self.generation.register_with(
            "logger exporter",
            Box::new(move || {
                Box::pin(async move {
                    let subscription = cleanup.lock().expect("exporter registration").take();
                    if let Some(subscription) = subscription {
                        subscription.unsubscribe();
                        if let Some(resources) = resources.upgrade() {
                            resources
                                .lock()
                                .expect("generation resources")
                                .exporters
                                .retain(|readers| !Arc::ptr_eq(readers, &subscription.readers));
                        }
                        subscription.readers.drain_leases(None).await;
                    }
                    Ok(())
                })
            }),
            || {
                let subscription = self.logger_service().exporter_owned(
                    options,
                    Arc::new(export),
                    Some((
                        Arc::downgrade(&self.generation),
                        self.fiber().expect("plugin owner").id(),
                    )),
                );
                self.resources
                    .lock()
                    .expect("generation resources")
                    .exporters
                    .push(subscription.readers.clone());
                *holder.lock().expect("exporter registration") = Some(subscription);
                Ok::<_, std::convert::Infallible>(())
            },
        );
        match effect {
            Ok(((), effect)) => Ok(effect),
            Err(crate::effect::RegistrationError::Closed(error)) => Err(error),
            Err(crate::effect::RegistrationError::Publish(error)) => match error {},
        }
    }
}

fn hyphenate(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars() {
        if character.is_uppercase() && !result.is_empty() {
            result.push('-');
        }
        result.extend(character.to_lowercase());
    }
    result
}
fn string(value: &LogValue) -> String {
    match value {
        LogValue::Text(value) | LogValue::Error(value) | LogValue::Json(value) => value.clone(),
        LogValue::Integer(value) => value.to_string(),
        LogValue::Number(value) => value.to_string(),
        LogValue::Bool(value) => value.to_string(),
        LogValue::Null => "null".into(),
        LogValue::Undefined => "undefined".into(),
    }
}
fn json(value: &LogValue) -> String {
    match value {
        LogValue::Text(value) => {
            let mut result = String::from("\"");
            for character in value.chars() {
                match character {
                    '\"' => result.push_str("\\\""),
                    '\\' => result.push_str("\\\\"),
                    '\n' => result.push_str("\\n"),
                    '\r' => result.push_str("\\r"),
                    '\t' => result.push_str("\\t"),
                    value if value < ' ' => result.push_str(&format!("\\u{:04x}", value as u32)),
                    value => result.push(value),
                }
            }
            result.push('\"');
            result
        }
        LogValue::Number(value) if !value.is_finite() => "null".into(),
        LogValue::Error(_) => "{}".into(),
        value => string(value),
    }
}
fn number(value: &LogValue) -> f64 {
    match value {
        LogValue::Number(value) => *value,
        LogValue::Integer(value) => *value as f64,
        LogValue::Null => 0.0,
        LogValue::Bool(value) => u8::from(*value).into(),
        LogValue::Text(value) => {
            if value.trim().is_empty() {
                0.0
            } else {
                value.trim().parse().unwrap_or(f64::NAN)
            }
        }
        _ => f64::NAN,
    }
}
