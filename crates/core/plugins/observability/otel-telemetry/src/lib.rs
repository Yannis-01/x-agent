//! Agent traces, metrics and logs over OTLP/HTTP. No process-wide provider or subscriber.
mod config;
mod content;
mod descriptor;
mod diagnostics;
mod env_access;
mod export;
mod plugin;
mod queue;
mod signals;
mod spool;
mod trace;
mod wire;

pub use config::{Config, ConfigError};
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, OtelTelemetryPlugin};

/// Local diagnostics only. Never route these back into the trace exporter.
pub const LOG_TARGET: &str = "codeagent_otel_telemetry";
