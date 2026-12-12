//! The Yuanbao provider registers into the web seam only when both secrets
//! are present, and its registration retires with the fiber.

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_web_fetch_http::WebRuntimePlugin;
use codeagent_plugin_web_search_tencent_cloud::{
    TENCENT_CLOUD_SEARCH_PROVIDER_ID, TencentCloudSearchConfig, TencentCloudSearchPlugin,
    TencentCloudSearchSettings,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::{error::Error, time::Duration};
use support::lookup_service;
use web_contracts::WebRuntime;

fn settings() -> TencentCloudSearchSettings {
    TencentCloudSearchSettings {
        secret_id: "test-id".into(),
        secret_key: "test-key".into(),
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
            TencentCloudSearchPlugin,
            TencentCloudSearchConfig {
                settings: Some(settings()),
            },
        )?)
        .await?;
    let web = lookup_service::<WebRuntime>(&context)?;
    let providers = web.list_providers();
    assert_eq!(providers.search.len(), 1);
    assert_eq!(providers.search[0].id, TENCENT_CLOUD_SEARCH_PROVIDER_ID);
    assert!(web.search_ready());

    fiber.dispose().await?;
    let web = lookup_service::<WebRuntime>(&context)?;
    assert!(web.list_providers().search.is_empty());
    assert!(!web.search_ready());
    Ok(())
}

#[tokio::test]
async fn without_credentials_the_plugin_mounts_but_publishes_no_provider()
-> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    context
        .spawn(PreparedPlugin::prepare(WebRuntimePlugin, ())?)
        .await?;

    let fiber = context
        .spawn(PreparedPlugin::prepare(
            TencentCloudSearchPlugin,
            TencentCloudSearchConfig { settings: None },
        )?)
        .await?;
    let web = lookup_service::<WebRuntime>(&context)?;
    assert!(web.list_providers().search.is_empty());
    assert!(!web.search_ready());

    fiber.dispose().await?;
    Ok(())
}
