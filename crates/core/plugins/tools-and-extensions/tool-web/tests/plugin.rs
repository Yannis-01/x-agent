//! 通过真实运行时装载插件，检验两个工具的注册、随搜索后端变化的可见性，
//! 以及退役时的撤销。

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_tool_web::{ToolWebConfig, ToolWebPlugin};
use cordis_plugin_sdk::{Context, PreparedPlugin, Runtime};
use std::{error::Error, sync::Arc};
use support::lookup_service;
use tool_execution_contracts::*;
use web_contracts::{
    WebRuntime, WebSearchProvider, WebSearchRequest, WebSearchResult, WebSearchSource,
};

fn registration(source: &str) -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new(source).expect("valid tool source"),
    )
}

/// A search backend whose availability the test controls.
struct ToggleSearch(std::sync::atomic::AtomicBool);

impl ToggleSearch {
    fn set(&self, available: bool) {
        self.0.store(available, std::sync::atomic::Ordering::SeqCst);
    }
}

impl WebSearchProvider for ToggleSearch {
    fn id(&self) -> &str {
        "toggle"
    }

    fn available(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn search(&self, _request: WebSearchRequest) -> web_contracts::WebSearchFuture<'_> {
        Box::pin(async move {
            Ok(WebSearchResult {
                content: None,
                sources: vec![WebSearchSource {
                    url: "https://example.com".into(),
                    title: None,
                    snippet: None,
                    summary: None,
                    published_at: None,
                }],
                truncated: false,
            })
        })
    }
}

async fn mount_web_tools(
    context: &Context,
) -> Result<(Arc<ToolAuthority>, cordis_plugin_sdk::FiberHandle), Box<dyn Error>> {
    let authority = support::mount_runtime(context).await?;
    context
        .spawn(PreparedPlugin::prepare(
            codeagent_plugin_web_fetch_http::WebRuntimePlugin,
            (),
        )?)
        .await?;
    let tools = context
        .spawn(PreparedPlugin::prepare(
            ToolWebPlugin,
            ToolWebConfig {
                scope: authority.root_scope(),
                fetch: registration("codeagent/tool/web-fetch"),
                search: registration("codeagent/tool/web-search"),
            },
        )?)
        .await?;
    Ok((authority, tools))
}

fn visible(service: &ToolRuntimeService, authority: &ToolAuthority, name: &str) -> bool {
    let access = ToolAccessPolicy::new(
        authority
            .caller("caller".into(), "session".into(), vec![])
            .expect("caller"),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .expect("access policy");
    service
        .lookup(&ToolName::new(name).expect("valid name"), &access)
        .expect("lookup")
        .is_some()
}

/// Yield until `condition` holds, so the plugin's tracking task can run.
async fn settle(mut condition: impl FnMut() -> bool) {
    for _ in 0..200 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the condition was not reached");
}

#[tokio::test]
async fn without_a_search_backend_only_fetch_is_visible() -> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let (authority, _tools) = mount_web_tools(&context).await?;
    let service = lookup_service::<ToolRuntimeService>(&context)?;
    assert!(visible(&service, &authority, "WebFetch"));
    assert!(
        !visible(&service, &authority, "WebSearch"),
        "a search tool that cannot be served must stay hidden"
    );
    Ok(())
}

#[tokio::test]
async fn search_follows_backend_readiness_and_retires_with_the_plugin() -> Result<(), Box<dyn Error>>
{
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let (authority, tools) = mount_web_tools(&context).await?;
    let service = lookup_service::<ToolRuntimeService>(&context)?;
    let web = lookup_service::<WebRuntime>(&context)?;
    assert!(!visible(&service, &authority, "WebSearch"));

    let backend = Arc::new(ToggleSearch(std::sync::atomic::AtomicBool::new(true)));
    let receipt = web.register_search(backend.clone())?;
    settle(|| visible(&service, &authority, "WebSearch")).await;

    // The backend withdraws on its own. The seam learns of it only when the
    // backend reports the change, which is the contract for stateful providers.
    backend.set(false);
    assert!(
        visible(&service, &authority, "WebSearch"),
        "availability is re-read only when the provider reports a change"
    );
    web.refresh_search();
    settle(|| !visible(&service, &authority, "WebSearch")).await;

    drop(receipt);

    tools.dispose().await?;
    assert!(
        !visible(&service, &authority, "WebFetch"),
        "fetch outlived its plugin"
    );
    assert!(
        !visible(&service, &authority, "WebSearch"),
        "search outlived its plugin"
    );
    Ok(())
}
