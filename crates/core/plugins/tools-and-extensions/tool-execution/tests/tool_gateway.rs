//! 工具门禁通过真实运行时代次保持权限路径和撤回行为。

use codeagent_plugin_tool_execution::{ToolGatewayPlugin, ToolGatewayService};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::{
    ApprovalCapability, ApprovalRisk, Budget, KernelTextGateway, TextOperation, TextToolCall,
    TextToolOutcome,
};
use core_contracts::{ApprovalId, CallContext, ErrorCategory};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

struct ApprovedOnly(Arc<AtomicUsize>);

impl KernelTextGateway for ApprovedOnly {
    async fn invoke(
        &self,
        _call: &TextToolCall,
        _approval: Option<&ApprovalId>,
        _context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        Ok(TextToolOutcome::Denied)
    }

    async fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        turn_version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.0.fetch_add(1, Ordering::Relaxed);
        assert_eq!(context.subject_id.as_str(), "owner");
        assert_eq!(turn_version, 7);
        assert_eq!(budget.used_tool_calls, 1);
        if approval.is_some_and(|approval| approval.as_str() == "approved") {
            Ok(TextToolOutcome::Completed(call.text.clone()))
        } else {
            Ok(TextToolOutcome::Denied)
        }
    }

    fn approval_capability(
        &self,
        _call: &TextToolCall,
        _context: &CallContext,
    ) -> Option<ApprovalCapability> {
        Some(ApprovalCapability {
            plugin_id: "fixture".into(),
            plugin_version: "1".into(),
            capability: "workspace.write".into(),
            action: "write".into(),
            parameter_digest: "digest".into(),
            permissions: Default::default(),
            risk: ApprovalRisk::High,
            policy_version: "1".into(),
        })
    }
}

#[tokio::test]
async fn gateway_forwards_bound_approval_and_rejects_new_calls_after_restart() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let calls = Arc::new(AtomicUsize::new(0));
    let preparation =
        PreparedPlugin::prepare(ToolGatewayPlugin::new(), ApprovedOnly(calls.clone()));
    let fiber = context.spawn(preparation.unwrap()).await.unwrap();
    let gateway = context
        .reflect()
        .get::<ToolGatewayService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let bound = gateway.as_ref().clone();
    let call = TextToolCall {
        call_id: "call".into(),
        operation: TextOperation::SaveArtifact,
        text: "fixture text".into(),
    };
    let invocation = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    );
    let mut budget = Budget::new(2, 1);
    budget.consume_tool_call().unwrap();

    assert_eq!(
        bound
            .approval_capability(&call, &invocation)
            .unwrap()
            .action,
        "write"
    );
    assert!(matches!(
        bound
            .invoke_for_turn(&call, None, invocation.clone(), 7, budget)
            .await
            .unwrap(),
        TextToolOutcome::Denied,
    ));
    let approved = ApprovalId::from("approved");
    assert!(matches!(
        bound.invoke_for_turn(&call, Some(&approved), invocation.clone(), 7, budget).await.unwrap(),
        TextToolOutcome::Completed(text) if text == "fixture text",
    ));

    fiber.restart().await.unwrap();
    assert!(bound.approval_capability(&call, &invocation).is_none());
    assert!(matches!(
        bound
            .invoke_for_turn(&call, Some(&approved), invocation.clone(), 7, budget)
            .await,
        Err(ErrorCategory::Unavailable),
    ));
    assert!(matches!(
        bound.invoke(&call, None, invocation.clone()).await,
        Err(ErrorCategory::Unavailable),
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    let current = context
        .reflect()
        .get::<ToolGatewayService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(matches!(
        current
            .invoke_for_turn(&call, Some(&approved), invocation, 7, budget)
            .await
            .unwrap(),
        TextToolOutcome::Completed(_),
    ));
    fiber.dispose().await.unwrap();
}
