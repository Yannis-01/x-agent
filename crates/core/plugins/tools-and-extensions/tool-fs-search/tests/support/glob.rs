#![allow(dead_code)]
use crate::{directory, runtime_support};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_tool_fs_search::{GlobConfig, GlobOptions, GlobPlugin, glob_rewriter};
use cordis_plugin_sdk::FiberHandle;
use core_contracts::*;
use serde_json::Value;
use std::{
    ffi::OsString,
    fs::{File, FileTimes},
    io::Write,
    num::NonZeroUsize,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use tool_execution_contracts::*;
pub struct Fixture {
    pub runtime: runtime_support::Fixture,
    pub native: LocalSubprocessHost,
    pub subprocess: FiberHandle,
    pub tool: FiberHandle,
    pub options: GlobOptions,
    pub root: directory::ShellTestDirectory,
    _rewriter: FiberHandle,
}
pub fn rg() -> OsString {
    let program = if cfg!(windows) { "rg.exe" } else { "rg" };
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|path| path.is_absolute())
        .map(|path| path.join(program))
        .find(|path| path.is_file())
        .expect("real ripgrep must be installed for this platform's Glob acceptance")
        .into_os_string()
}
impl Fixture {
    pub async fn new() -> Self {
        Self::configured(|_| {}).await
    }
    pub async fn configured(adjust: impl FnOnce(&mut GlobOptions)) -> Self {
        let root = directory::ShellTestDirectory::create();
        let runtime = runtime_support::Fixture::new().await;
        let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
            capacity: NonZeroUsize::new(8).unwrap(),
            retirement_observation_timeout: Duration::from_secs(5),
            post_kill_confirmation_timeout: Duration::from_secs(3),
        })
        .unwrap();
        let subprocess = runtime
            .context
            .plugin(LocalSubprocessExecutorPlugin, native.executor())
            .await
            .unwrap();
        let mut options = GlobOptions {
            program: rg(),
            cwd: root.path().to_owned(),
            env: Default::default(),
            hidden: true,
            no_ignore: true,
            follow: !cfg!(windows),
            heavy_directory_globs: ["node_modules", "dist", "build", ".next", ".turbo", "target"]
                .into_iter()
                .map(|name| format!("**/{name}/**"))
                .collect(),
            deny_globs: Vec::new(),
            timeout: Duration::from_secs(20),
            termination_grace: Duration::from_millis(50),
            max_output_bytes: NonZeroUsize::new(65536).unwrap(),
        };
        adjust(&mut options);
        let (rewrite, rewriter) = runtime
            .install_rewriter(
                runtime.authority.root_scope(),
                0,
                glob_rewriter(options.clone()),
            )
            .await;
        let tool = runtime
            .context
            .plugin(
                GlobPlugin,
                GlobConfig {
                    scope: runtime.authority.root_scope(),
                    registration: runtime_support::options(),
                    options: options.clone(),
                    required_rewrite: rewrite,
                },
            )
            .await
            .unwrap();
        Self {
            runtime,
            native,
            subprocess,
            tool,
            options,
            root,
            _rewriter: rewriter,
        }
    }
    pub fn file(&self, name: &str, seconds: u64) {
        let path = self.root.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(path).unwrap();
        file.write_all(b"fixture").unwrap();
        file.set_times(
            FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds)),
        )
        .unwrap();
    }
    pub async fn fault(mode: &str, adjust: impl FnOnce(&mut GlobOptions)) -> Self {
        let mut f = Self::new().await;
        f.tool.dispose().await.unwrap();
        let source = f.root.path().join("glob_engine.rs");
        let program = f.root.path().join(if cfg!(windows) {
            "glob_engine.exe"
        } else {
            "glob_engine"
        });
        std::fs::write(&source, include_str!("../fixtures/glob_engine.rs.txt")).unwrap();
        let output =
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg("--edition=2024")
                .arg("--crate-name=glob_engine_fixture")
                .arg(&source)
                .arg("-o")
                .arg(&program)
                .output()
                .unwrap();
        assert!(
            output.status.success(),
            "compile native fault fixture: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::write(f.root.path().join("engine-mode.control"), mode).unwrap();
        f.options.program = program.into_os_string();
        adjust(&mut f.options);
        let (rewrite, rewriter) = f
            .runtime
            .install_rewriter(
                f.runtime.authority.root_scope(),
                0,
                glob_rewriter(f.options.clone()),
            )
            .await;
        f.tool = f
            .runtime
            .context
            .plugin(
                GlobPlugin,
                GlobConfig {
                    scope: f.runtime.authority.root_scope(),
                    registration: runtime_support::options(),
                    options: f.options.clone(),
                    required_rewrite: rewrite,
                },
            )
            .await
            .unwrap();
        f._rewriter = rewriter;
        f
    }
    pub fn begin(
        &self,
    ) -> (
        tokio::task::JoinHandle<Arc<ToolInvocationResult>>,
        CancellationToken,
    ) {
        let original = self.runtime.call_context();
        let mut request = original.request().clone();
        request.deadline = std::time::Instant::now() + Duration::from_secs(30);
        let context = ToolCallContext::new(request, original.access().clone()).unwrap();
        let cancellation = context.request().cancellation_token.clone();
        let service = self.runtime.service.clone();
        let waiting = tokio::spawn(async move {
            match service
                .prepare(
                    runtime_support::call("Glob", serde_json::json!({"pattern":"*.txt"})),
                    context,
                )
                .await
                .unwrap()
            {
                ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
                ToolPreparation::Finished(result) => result,
            }
        });
        (waiting, cancellation)
    }
    pub async fn started(&self) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !self.root.path().join("engine-started.control").exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("actual native fault engine start marker");
        assert_eq!(self.native.snapshot().occupied, 1);
    }
    pub async fn released(&self) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.native.snapshot().occupied != 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("native process-range release proof");
    }
    pub async fn invoke(&self, arguments: Value) -> Arc<ToolInvocationResult> {
        self.runtime
            .invoke(
                runtime_support::call("Glob", arguments),
                self.runtime.call_context(),
            )
            .await
    }
    pub async fn close(self) {
        let report = self.tool.dispose().await.unwrap();
        assert!(report.cleanup_failures.is_empty());
        runtime_support::slots(&self.runtime.host, 0).await;
        self.subprocess.dispose().await.unwrap();
        assert_eq!(self.native.snapshot().occupied, 0);
        assert_eq!(self.native.snapshot().cleanup_failure_count, 0);
        self.runtime.fiber.dispose().await.unwrap();
    }
}
pub fn result(value: &ToolInvocationResult) -> &ToolResult {
    match value.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("unexpected Glob result: {other:?}"),
    }
}
pub fn paths(value: &ToolInvocationResult) -> Vec<String> {
    serde_json::from_value(result(value).structured.as_ref().unwrap()["paths"].clone()).unwrap()
}

/// Errors raised after execution began are sent through the after hook.
pub fn assert_execution_failure(invocation: &ToolInvocationResult, expected: ToolRuntimeError) {
    let out = result(invocation);
    assert!(
        out.is_error && !out.truncated && out.structured.is_none(),
        "{out:?}"
    );
    if matches!(expected, ToolRuntimeError::Execution { .. }) {
        assert!(out.content.starts_with(&expected.to_string()), "{out:?}");
    } else {
        assert_eq!(out.content, expected.to_string());
    }
}
