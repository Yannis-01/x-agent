mod service_snapshot;
use codeagent_plugin_hook_management::{CodeAgentHooksConfig, CodeAgentHooksPlugin};
use cordis_plugin_sdk::{FiberHandle, Runtime};
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::*;
use serde_json::{Value, json};
pub use service_snapshot::TestServiceSnapshot;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
pub struct Host {
    pub raw: HookRawOutput,
    pub calls: AtomicUsize,
    pub inputs: Mutex<Vec<Value>>,
    pub deliveries: Mutex<Vec<HookResult>>,
    pub delay: Duration,
    pub allow_http: bool,
}
impl Default for Host {
    fn default() -> Self {
        Self {
            raw: HookRawOutput {
                exit_code: 0,
                stdout: "{}".into(),
                stderr: String::new(),
                environment_script: None,
            },
            calls: AtomicUsize::new(0),
            inputs: Mutex::new(Vec::new()),
            deliveries: Mutex::new(Vec::new()),
            delay: Duration::ZERO,
            allow_http: false,
        }
    }
}
impl HookHost for Host {
    fn workspace_trusted<'a>(&'a self, _: &'a ExecuteCodeAgentHookRequest) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn callback<'a>(
        &'a self,
        call: &'a HookInvocation,
        _: &'a CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inputs.lock().unwrap().push(call.request.input.clone());
            Ok(CallbackOutput::Full(
                serde_json::from_str(&self.raw.stdout).unwrap(),
            ))
        })
    }

    fn authorize<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        Box::pin(async {
            Ok(HookGrants {
                allow: true,
                rewrite: true,
                context: true,
                environment: true,
            })
        })
    }
    fn authorize_http<'a>(
        &'a self,
        _: &'a HookInvocation,
        _: &'a str,
        ips: &'a [std::net::IpAddr],
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if self.allow_http && ips.iter().all(|ip| ip.is_loopback()) {
                Ok(())
            } else {
                Err(HookError::Denied("HTTP whitelist".into()))
            }
        })
    }
    fn matches<'a>(&'a self, _: &'a str, _: &'a str) -> HookFuture<'a, bool> {
        Box::pin(async { Err(HookError::Unavailable("JS matcher".into())) })
    }
    fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn execute<'a>(&'a self, invocation: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inputs
                .lock()
                .unwrap()
                .push(invocation.request.input.clone());
            tokio::time::sleep(self.delay).await;
            Ok(self.raw.clone())
        })
    }
    fn deliver<'a>(
        &'a self,
        _: &'a ExecuteCodeAgentHookRequest,
        result: HookResult,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.deliveries.lock().unwrap().push(result);
            Ok(())
        })
    }
}
pub fn registration(settings: Value) -> HookRegistration {
    HookRegistration {
        origin: HookOrigin {
            dialect: HookDialect::CodeAgent,
            id: "source".into(),
            level: HookLevel::User,
            kind: HookSourceKind::Settings,
            cwd: std::env::current_dir().unwrap(),
            session_id: None,
            content_hash: "approved-test-content".into(),
            security: false,
        },
        settings,
    }
}
pub fn definition(event: &str, handler: Value) -> Value {
    json!({"hooks":{event:[{"hooks":[handler]}]}})
}
pub fn request(event: &str) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: event.into(),
        cwd: std::env::current_dir().unwrap(),
        session_id: "session".into(),
        input: json!({"tool_name":"Bash","tool_input":{"command":"echo original"}}),
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(3),
        non_interactive: false,
    }
}
pub async fn mount(
    runtime: &Runtime,
    host: Arc<dyn HookHost>,
    registrations: Vec<HookRegistration>,
) -> (FiberHandle, Arc<CodeAgentHooksService>) {
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig {
                report_sink: None,
                host,
                registrations,
                disable_all_hooks: false,
            },
        )
        .await
        .unwrap();
    (
        fiber,
        ctx.service_snapshot::<CodeAgentHooksService>().unwrap(),
    )
}

// Compiled per test binary; not every binary mounts a recording sink.
#[allow(dead_code)]
#[derive(Default)]
pub struct RecordingSink(pub Mutex<Vec<HookExecutionRecord>>);
impl HookReportSink for RecordingSink {
    fn try_emit(&self, record: HookExecutionRecord) -> Result<(), Box<HookExecutionRecord>> {
        self.0.lock().unwrap().push(record);
        Ok(())
    }
}
#[allow(dead_code)]
pub async fn mount_with_sink(
    runtime: &Runtime,
    host: Arc<dyn HookHost>,
    registrations: Vec<HookRegistration>,
    sink: Arc<RecordingSink>,
) -> (FiberHandle, Arc<CodeAgentHooksService>) {
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig {
                report_sink: Some(sink),
                host,
                registrations,
                disable_all_hooks: false,
            },
        )
        .await
        .unwrap();
    (
        fiber,
        ctx.service_snapshot::<CodeAgentHooksService>().unwrap(),
    )
}
