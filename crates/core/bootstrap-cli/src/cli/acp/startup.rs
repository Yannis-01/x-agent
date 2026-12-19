//! Product ACP fast path. Only the documented ACP arguments follow the selector.
use super::super::{BuildMetadata, options, run_service};
use std::{ffi::OsString, process::ExitCode};

/// Process defaults and SDK credentials supplied by the editor.
#[derive(Default)]
pub struct AcpStartup {
    environment: Vec<(&'static str, String)>,
    app_id: Option<String>,
    api_key: Option<String>,
    mcp_args: Vec<OsString>,
}

impl AcpStartup {
    /// Reads both forms of valued options, preserving repeated directory options.
    pub fn parse(args: impl Iterator<Item = OsString>) -> Self {
        let mut startup = Self::default();
        let mut directories = Vec::new();
        let mut plugins = Vec::new();
        let mut args = args.peekable();
        while let Some(arg) = args.next() {
            let Some(flag) = arg.to_str() else { continue };
            let (name, inline) = flag
                .split_once('=')
                .map_or((flag, None), |(k, v)| (k, Some(v)));
            if name == "--allow-dangerously-skip-permissions" && inline.is_none() {
                startup
                    .environment
                    .push(("CODEAGENT3_ACP_ALLOW_BYPASS_PERMISSIONS", "true".into()));
                continue;
            }
            if name == "--strict-mcp-config" && inline.is_none() {
                startup.mcp_args.push(arg);
                continue;
            }
            if name == "--mcp-config" {
                startup.mcp_args.push("--mcp-config".into());
                if let Some(value) = inline
                    .map(OsString::from)
                    .or_else(|| args.next_if(|arg| !arg.to_string_lossy().starts_with("--")))
                {
                    startup.mcp_args.push(value);
                }
                continue;
            }
            if !matches!(
                name,
                "--permission-mode"
                    | "--add-dir"
                    | "--plugin-dir"
                    | "--disabled-mcp-servers"
                    | "--appId"
                    | "--apiKey"
            ) {
                continue;
            }
            let value = inline.map(str::to_owned).or_else(|| {
                args.next_if(|v| !v.to_string_lossy().starts_with("--"))
                    .and_then(|v| v.into_string().ok())
            });
            let Some(value) = value.filter(|v| !v.is_empty()) else {
                continue;
            };
            match name {
                "--permission-mode" => startup.environment.push(("ACP_PERMISSION_MODE", value)),
                "--disabled-mcp-servers" => startup
                    .environment
                    .push(("CODEAGENT3_LOCKED_MCP_SERVERS", value)),
                "--add-dir" => directories.push(value),
                "--plugin-dir" => plugins.push(value),
                "--appId" => startup.app_id = Some(value),
                "--apiKey" => startup.api_key = Some(value),
                _ => unreachable!(),
            }
        }
        for (key, values) in [
            ("CODEAGENT3_ACP_ADD_DIRS", directories),
            ("CODEAGENT3_PLUGIN_DIRS", plugins),
        ] {
            if !values.is_empty() {
                startup
                    .environment
                    .push((key, serde_json::to_string(&values).expect("string array")));
            }
        }
        startup.environment.extend([
            ("CODEAGENT3_ACP_MODE", "true".into()),
            ("CODEAGENT3_DISABLE_BACKGROUND_TASKS", "1".into()),
        ]);
        if std::env::var_os("CODEAGENT3_ENTRYPOINT").is_none() {
            startup
                .environment
                .push(("CODEAGENT3_ENTRYPOINT", "cli3.x".into()));
        }
        startup
    }

    /// Environment to install at process entry, before starting worker threads.
    pub fn environment(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.environment.iter().map(|(k, v)| (*k, v.as_str()))
    }

    /// Runs the stdio host using the private SDK credentials for this invocation.
    pub fn run(self, build: BuildMetadata, connect: super::AcpConnect) -> ExitCode {
        let result = core_bootstrap_runtime::host::run(async move {
            let mut options = options(std::iter::once("--acp".into()).chain(self.mcp_args))?
                .expect("ACP options");
            options.acp_connect = Some(connect);
            options.acp_credentials = (self.app_id, self.api_key);
            run_service(options, None, false, None, None, build).await
        });
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("CodeAgent service error: {error}");
                ExitCode::FAILURE
            }
        }
    }
}
