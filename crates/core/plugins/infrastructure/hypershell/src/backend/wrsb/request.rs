//! The JSON request handed to WinRestrictedSandbox.
//!
//! It is written to the program's standard input, so no request file is
//! created. Field names follow the sandbox's own request format; `domains` is
//! the field the sandbox still has to add.

use sandbox_execution_contracts::{Mode, SandboxRunRequest};
use serde::Serialize;
use std::collections::BTreeMap;

/// The request of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunRequest {
    pub version: u16,
    pub backend: Backend,
    pub argv: Vec<String>,
    pub cwd: String,
    pub policy: Policy,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: u64,
    pub audit: Audit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    Unelevated,
    Elevated,
}

impl Backend {
    pub fn of(mode: Mode) -> Self {
        match mode {
            Mode::Elevated => Self::Elevated,
            Mode::Unelevated => Self::Unelevated,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Policy {
    /// `blocked` or `allowed`.
    pub network: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write_roots: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny_read: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read_roots: Vec<String>,
    /// Allowed and denied hosts. WinRestrictedSandbox has to add this field.
    #[serde(skip_serializing_if = "Domains::is_empty")]
    pub domains: Domains,
    pub resources: Resources,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Domains {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied: Vec<String>,
}

impl Domains {
    fn is_empty(&self) -> bool {
        self.allowed.is_empty() && self.denied.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resources {
    /// The sandbox's own ceiling; a run can only lower it.
    pub wall_time_ms: u64,
    /// The sandbox's own ceiling; a run can only lower it.
    pub max_output_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Audit {
    /// Only decides whether a local audit file is written.
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    pub format: &'static str,
}

/// Everything a request needs that is not in the run request itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    pub mode: Mode,
}

impl Default for RequestContext {
    fn default() -> Self {
        Self {
            mode: Mode::Unelevated,
        }
    }
}

/// Why a run request cannot be expressed for WinRestrictedSandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// The sandbox only accepts Unicode paths and arguments.
    NotUnicode(&'static str),
}

/// Build the JSON request for `request` running in `context.mode`.
///
/// Unelevated refuses read grants, denied reads and a network block, so those
/// are only sent for an elevated run; the caller has already agreed to drop
/// what the mode cannot enforce.
pub fn build_request(
    request: &SandboxRunRequest,
    context: &RequestContext,
) -> Result<RunRequest, RequestError> {
    let elevated = context.mode == Mode::Elevated;
    let text = |value: &std::ffi::OsStr, what: &'static str| {
        value
            .to_str()
            .map(str::to_owned)
            .ok_or(RequestError::NotUnicode(what))
    };
    let paths = |paths: &[std::path::PathBuf]| -> Result<Vec<String>, RequestError> {
        paths
            .iter()
            .map(|path| text(path.as_os_str(), "path"))
            .collect()
    };
    let argv = request
        .argv
        .iter()
        .map(|argument| text(argument, "argument"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut env = BTreeMap::new();
    for (key, value) in &request.env {
        if let Some(value) = value {
            env.insert(text(key, "environment name")?, text(value, "environment value")?);
        }
    }
    let fs = &request.restrictions.filesystem;
    let network = &request.restrictions.network;
    Ok(RunRequest {
        version: 1,
        backend: Backend::of(context.mode),
        argv,
        cwd: text(request.cwd.as_os_str(), "cwd")?,
        policy: Policy {
            network: if network.blocked { "blocked" } else { "allowed" },
            write_roots: paths(&fs.read_write)?,
            deny_read: if elevated { paths(&fs.deny_read)? } else { Vec::new() },
            read_roots: if elevated { paths(&fs.read_only)? } else { Vec::new() },
            domains: Domains {
                allowed: if elevated { network.allowed_hosts.clone() } else { Vec::new() },
                denied: Vec::new(),
            },
            resources: Resources {
                wall_time_ms: request.timeout.map(|timeout| timeout.as_millis() as u64).unwrap_or(0),
                max_output_bytes: request.max_output_bytes,
            },
        },
        env,
        timeout_ms: request.timeout.map(|timeout| timeout.as_millis() as u64),
        max_output_bytes: request.max_output_bytes,
        audit: Audit {
            enabled: request.audit_log_directory.is_some(),
            directory: request
                .audit_log_directory
                .as_ref()
                .and_then(|path| path.to_str().map(str::to_owned)),
            format: "json",
        },
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/backend/wrsb/request.rs"]
mod tests;
