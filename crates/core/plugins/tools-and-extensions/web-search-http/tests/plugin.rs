//! The provider plugin registers into the web seam and follows its own
//! readiness; withdrawing the fiber takes the registration with it.

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_web_fetch_http::WebRuntimePlugin;
use codeagent_plugin_web_search_http::{
    LOCAL_SEARCH_PROVIDER_ID, WebSearchHttpConfig, WebSearchHttpPlugin, WebSearchHttpSettings,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::{error::Error, time::Duration};
use support::lookup_service;
use web_contracts::WebRuntime;

fn settings() -> WebSearchHttpSettings {
    WebSearchHttpSettings {
        url: "https://search.example/api".into(),
        headers: Vec::new(),
        body: serde_json::json!({"q": "{{query}}"}),
        top_k: 10,
        results_path: None,
        url_fields: vec!["url".into()],
        title_fields: vec!["title".into()],
        snippet_fields: vec!["snippet".into()],
        summary_fields: vec!["rawContent".into()],
        published_fields: vec!["date".into()],
        summary_paths: Vec::new(),
        timeout: Duration::from_secs(5),
    }
}

#[tokio::test]
async fn the_provider_registers_and_retires_with_its_fiber() -> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    context
        .spawn(PreparedPlugin::prepare(WebRuntimePlugin, ())?)
        .await?;

    let fiber = context
        .spawn(PreparedPlugin::prepare(
            WebSearchHttpPlugin,
            WebSearchHttpConfig {
                settings: Some(settings()),
            },
        )?)
        .await?;
    let web = lookup_service::<WebRuntime>(&context)?;
    let providers = web.list_providers();
    assert_eq!(providers.search.len(), 1);
    assert_eq!(providers.search[0].id, LOCAL_SEARCH_PROVIDER_ID);
    assert!(web.search_ready());

    fiber.dispose().await?;
    let web = lookup_service::<WebRuntime>(&context)?;
    assert!(
        web.list_providers().search.is_empty(),
        "disposing the provider fiber must unregister it"
    );
    assert!(!web.search_ready());
    Ok(())
}

#[tokio::test]
async fn without_an_endpoint_the_plugin_mounts_but_publishes_no_provider()
-> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    context
        .spawn(PreparedPlugin::prepare(WebRuntimePlugin, ())?)
        .await?;

    let fiber = context
        .spawn(PreparedPlugin::prepare(
            WebSearchHttpPlugin,
            WebSearchHttpConfig { settings: None },
        )?)
        .await?;
    let web = lookup_service::<WebRuntime>(&context)?;
    assert!(web.list_providers().search.is_empty());
    assert!(!web.search_ready());

    fiber.dispose().await?;
    Ok(())
}
