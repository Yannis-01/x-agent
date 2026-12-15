//! Real Runtime and concrete Grep plugin over the already-real FS/Native/ISEP fixture.
#![allow(dead_code)]
use crate::{grep_support, runtime_support};
use codeagent_plugin_tool_fs_search::*;
use codeagent_plugin_tool_runtime::{ToolRuntimeHost, ToolRuntimeProviderPlugin};
use cordis_plugin_sdk::FiberHandle;
use core_contracts::*;
use serde_json::Value;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

pub struct Fixture {
    pub backend: grep_support::Fixture,
    pub authority: Arc<ToolAuthority>,
    pub host: Arc<ToolRuntimeHost>,
    pub runtime_fiber: FiberHandle,
    pub runtime: Arc<ToolRuntimeService>,
    pub tool: FiberHandle,
    pub config: GrepConfig,
    pub rewriter: FiberHandle,
}
impl Fixture {
    pub async fn new() -> Self {
        Self::configured(|_| {}).await
    }
    pub async fn configured(adjust: impl FnOnce(&mut GrepConfig)) -> Self {
        let backend = grep_support::Fixture::new().await;
        let authority = Arc::new(ToolAuthority::new());
        let host = Arc::new(
            ToolRuntimeHost::new(
                Arc::clone(&authority),
                runtime_support::limits(),
                tokio::runtime::Handle::current(),
                runtime_support::test_recorder(),
            )
            .unwrap(),
        );
        let context = backend.runtime.context();
        let runtime_fiber = context
            .plugin(ToolRuntimeProviderPlugin, host.clone())
            .await
            .unwrap();
        let runtime = crate::runtime_support::lookup::<ToolRuntimeService>(&context).unwrap();
        let (rewrite, rewriter) = runtime_support::Fixture::rewriter_receipt(
            &context,
            authority.root_scope(),
            codeagent_plugin_tool_fs_search::grep_rewriter(backend.options.clone()),
        )
        .await;
        let mut config = GrepConfig {
            scope: authority.root_scope(),
            registration: runtime_support::options(),
            options: backend.options.clone(),
            required_rewrite: rewrite,
            required_before: Vec::new(),
            guards: Vec::new(),
            kia: backend.kia.clone(),
        };
        adjust(&mut config);
        let tool = context.plugin(GrepPlugin, config.clone()).await.unwrap();
        Self {
            backend,
            authority,
            host,
            runtime_fiber,
            runtime,
            tool,
            config,
            rewriter,
        }
    }
    /// Withdraw the exact rewriter producer the definition depends on.
    pub async fn retire_rewriter(&self) {
        self.rewriter.dispose().await.unwrap();
    }
    pub fn policy(&self) -> ToolAccessPolicy {
        ToolAccessPolicy::new(
            self.authority
                .caller("caller".into(), "session".into(), vec![])
                .unwrap(),
            self.authority.root_scope(),
            None,
            Default::default(),
        )
        .unwrap()
    }
    pub fn context(&self) -> ToolCallContext {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(30),
            "subject".into(),
        );
        request.session_id = Some("session".into());
        ToolCallContext::new(request, self.policy()).unwrap()
    }
    pub async fn prepare(&self, value: Value) -> ToolPreparation {
        self.runtime
            .prepare(runtime_support::call("Grep", value), self.context())
            .await
            .unwrap()
    }
    pub async fn invoke(&self, value: Value) -> Arc<ToolInvocationResult> {
        match self.prepare(value).await {
            ToolPreparation::Ready(prepared) => self.runtime.invoke(prepared).await.unwrap(),
            ToolPreparation::Finished(result) => result,
        }
    }
    pub async fn idle(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.host.active_calls() != 0 || self.host.active_execution_tasks() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        self.backend.idle().await;
    }
    pub async fn close(self) {
        assert!(
            self.tool
                .dispose()
                .await
                .unwrap()
                .cleanup_failures
                .is_empty()
        );
        self.idle().await;
        assert!(
            self.runtime_fiber
                .dispose()
                .await
                .unwrap()
                .cleanup_failures
                .is_empty()
        );
        self.backend.close().await;
    }
}
pub fn result(value: &ToolInvocationResult) -> &ToolResult {
    match value.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("unexpected Grep result: {other:?}"),
    }
}
