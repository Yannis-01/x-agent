//! Runtime-only Rust callbacks and SDK callbackId dispatch; no JS function enters the kernel.
use hook_management_contracts::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, RwLock},
};
pub trait RustHookCallback: Send + Sync {
    fn invoke<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, CallbackOutput>;
}
impl<F> RustHookCallback for F
where
    F: Fn(HookInvocation) -> HookFuture<'static, CallbackOutput> + Send + Sync,
{
    fn invoke<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, CallbackOutput> {
        self(call.clone())
    }
}
type CallbackTable = HashMap<String, (CallbackMode, Arc<dyn RustHookCallback>)>;
pub struct CallbackHookHost {
    delegate: Arc<dyn HookHost>,
    callbacks: RwLock<CallbackTable>,
}
impl CallbackHookHost {
    pub fn new(delegate: Arc<dyn HookHost>) -> Self {
        Self {
            delegate,
            callbacks: RwLock::new(HashMap::new()),
        }
    }
    pub fn register_callback(
        &self,
        id: String,
        mode: CallbackMode,
        callback: Arc<dyn RustHookCallback>,
    ) -> Result<(), HookError> {
        if id.is_empty() || mode == CallbackMode::SdkProxy {
            return Err(HookError::Invalid(
                "SDK callbacks belong to control channel".into(),
            ));
        }
        let mut callbacks = self.callbacks.write().unwrap();
        if callbacks.contains_key(&id) {
            agent_telemetry::event!(Warn, "hook.callback.overwrite");
            tracing::warn!("hook.callback.overwrite");
        }
        callbacks.insert(id, (mode, callback));
        Ok(())
    }
    pub fn remove_callback(&self, id: &str) {
        self.callbacks.write().unwrap().remove(id);
    }
}
impl HookHost for CallbackHookHost {
    fn workspace_trusted<'a>(
        &'a self,
        request: &'a ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, bool> {
        self.delegate.workspace_trusted(request)
    }

    fn callback<'a>(
        &'a self,
        call: &'a HookInvocation,
        reference: &'a CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        Box::pin(async move {
            if reference.mode == CallbackMode::SdkProxy {
                return self.delegate.callback(call, reference).await;
            }
            let (mode, callback) = self
                .callbacks
                .read()
                .unwrap()
                .get(&reference.callback_id)
                .cloned()
                .ok_or_else(|| HookError::Unavailable("callback id expired".into()))?;
            if mode != reference.mode {
                return Err(HookError::Invalid("callback mode mismatch".into()));
            }
            let output = callback.invoke(call).await?;
            match (&output, mode) {
                (CallbackOutput::Boolean(_), CallbackMode::Boolean)
                | (CallbackOutput::Full(_) | CallbackOutput::Detached, CallbackMode::Full) => {
                    Ok(output)
                }
                _ => Err(HookError::Invalid("callback output mode mismatch".into())),
            }
        })
    }
    fn environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        self.delegate.environment(call)
    }
    fn authorize_http<'a>(
        &'a self,
        call: &'a HookInvocation,
        url: &'a str,
        ips: &'a [std::net::IpAddr],
    ) -> HookFuture<'a, ()> {
        self.delegate.authorize_http(call, url, ips)
    }
    fn http_environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        self.delegate.http_environment(call)
    }
    fn authorize<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        self.delegate.authorize(call)
    }
    fn matches<'a>(&'a self, pattern: &'a str, value: &'a str) -> HookFuture<'a, bool> {
        self.delegate.matches(pattern, value)
    }
    fn condition<'a>(&'a self, rule: &'a str, input: &'a Value) -> HookFuture<'a, bool> {
        self.delegate.condition(rule, input)
    }
    fn deliver<'a>(
        &'a self,
        req: &'a ExecuteCodeAgentHookRequest,
        result: HookResult,
    ) -> HookFuture<'a, ()> {
        self.delegate.deliver(req, result)
    }
    fn attach_mcp_executor(&self, executor: mcp_contracts::hooks::McpToolHookExecutorService) {
        self.delegate.attach_mcp_executor(executor);
    }
    fn attach_readonly_agent(&self, runner: hook_management_contracts::ReadonlyAgentRunner) {
        self.delegate.attach_readonly_agent(runner);
    }
    fn attach_prompt_runner(&self, runner: hook_management_contracts::PromptRunner) {
        self.delegate.attach_prompt_runner(runner);
    }
    fn execute<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        self.delegate.execute(call)
    }
}
