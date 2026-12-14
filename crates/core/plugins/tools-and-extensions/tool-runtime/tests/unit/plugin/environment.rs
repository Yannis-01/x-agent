//! The `tool.environment` waterfall of one call, as the real runtime dispatches it.
use super::*;
use codeagent_plugin_tool_runtime::ToolRuntimeLimits;
use cordis_plugin_sdk::{CallbackError, InjectSpec, Listener, Plugin, PluginRunContext};
use tool_execution_contracts::{
    ToolCallContext, ToolEnvironmentContribution, ToolEnvironmentEvent, ToolExecutor, ToolOutcome,
};

use crate::runtime_unit_support as support;
use serde_json::json;
use std::sync::{Arc, Mutex};
use support::*;

/// Mounts environment contributors on the runtime, in the order given.
struct Contributor;
struct Contributors(Vec<Listener<ToolEnvironmentEvent>>);
impl Plugin for Contributor {
    type Config = Contributors;
    type Input = Contributors;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "test.environment-contributor"
    }
    fn prepare(&self, config: Contributors) -> Result<Contributors, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Contributors) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Contributors,
    ) -> Result<(), Self::ApplyError> {
        for listener in &config.0 {
            context
                .on(listener.clone())
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }
}

/// A contributor that adds one variable over what the listeners after it collected.
fn setting(name: &'static str, value: &'static str) -> Listener<ToolEnvironmentEvent> {
    Listener::<ToolEnvironmentEvent>::around(move |_, request, next| {
        Box::pin(async move {
            let collected = next.run(request).await?;
            Ok(ToolEnvironmentContribution::new()
                .set(name, value)
                .over(&collected))
        })
    })
}

/// A tool that reports the environment it was handed, as its raw output.
fn reporting(seen: Arc<Mutex<Vec<ToolEnvironmentContribution>>>) -> ToolExecutor {
    Arc::new(move |execution| {
        let seen = seen.clone();
        Box::pin(async move {
            seen.lock()
                .unwrap()
                .push(execution.prepared().context().environment().clone());
            Ok(raw_text("done"))
        })
    })
}

async fn environment_of(
    contributors: Vec<Listener<ToolEnvironmentEvent>>,
) -> ToolEnvironmentContribution {
    let f = Fixture::new(1).await;
    if !contributors.is_empty() {
        f.context
            .plugin(Contributor, Contributors(contributors))
            .await
            .unwrap();
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    f.register(tool("environment.report", reporting(seen.clone())));
    let result = f
        .invoke(call("environment.report", json!({})), f.call_context())
        .await;
    assert!(matches!(result.outcome(), Ok(ToolOutcome::Completed(_))));
    f.fiber.dispose().await.unwrap();
    let mut seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    seen.remove(0)
}

#[tokio::test]
async fn without_a_contributor_the_call_runs_with_an_empty_environment() {
    assert!(environment_of(Vec::new()).await.is_empty());
}

#[tokio::test]
async fn a_contributor_sets_a_variable_the_tool_body_receives() {
    let environment = environment_of(vec![setting("HOOK_VALUE", "ready")]).await;
    assert_eq!(
        environment.entries().get("HOOK_VALUE"),
        Some(&Some("ready".to_owned()))
    );
}

#[tokio::test]
async fn the_contributor_registered_first_wins() {
    let environment = environment_of(vec![
        setting("SHARED", "first"),
        setting("SHARED", "second"),
        setting("SECOND_ONLY", "second"),
    ])
    .await;
    assert_eq!(
        environment.entries().get("SHARED"),
        Some(&Some("first".to_owned()))
    );
    assert_eq!(
        environment.entries().get("SECOND_ONLY"),
        Some(&Some("second".to_owned()))
    );
}

#[tokio::test]
async fn a_failing_contributor_leaves_the_call_with_no_contribution() {
    let failing = Listener::<ToolEnvironmentEvent>::around(|_, request, next| {
        Box::pin(async move {
            let _ = next.run(request).await?;
            Err(CallbackError::new("contributor broke"))
        })
    });
    let environment = environment_of(vec![setting("HOOK_VALUE", "ready"), failing]).await;
    assert!(environment.is_empty());
}

#[tokio::test]
async fn a_contributor_that_never_answers_cannot_hold_the_call_past_its_deadline() {
    let f = Fixture::with_limits(ToolRuntimeLimits {
        max_json_depth: std::num::NonZeroUsize::new(32).unwrap(),
        cancellation_poll: std::time::Duration::from_millis(2),
        progress_interval: std::time::Duration::from_millis(20),
        governance_timeout: Some(std::time::Duration::from_secs(2)),
    })
    .await;
    let stalled = Listener::<ToolEnvironmentEvent>::around(|_, _, _| {
        Box::pin(async { std::future::pending().await })
    });
    f.context
        .plugin(Contributor, Contributors(vec![stalled]))
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    f.register(tool("environment.stalled", reporting(seen.clone())));
    let mut context = f.call_context();
    let mut request = context.request().clone();
    request.deadline = std::time::Instant::now() + std::time::Duration::from_millis(80);
    context = ToolCallContext::new(request, f.policy()).unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        f.invoke(call("environment.stalled", json!({})), context),
    )
    .await
    .expect("the call settles without the contributor");
    // The local stage already owns the call when collection is interrupted,
    // so the runtime settles it as a failed execution rather than a call error.
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(result)) if result.is_error)
            || matches!(result.outcome(), Err(_)),
        "the call must settle as a failure: {:?}",
        result.outcome()
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "the tool body must not run after the call timed out"
    );
    f.fiber.dispose().await.unwrap();
}
