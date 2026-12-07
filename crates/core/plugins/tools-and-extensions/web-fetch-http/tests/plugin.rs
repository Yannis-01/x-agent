//! The provider plugin registers into the web seam; withdrawing the fiber
//! takes the registration with it.

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_web_fetch_http::{
    HttpFetchLimits, LOCAL_FETCH_PROVIDER_ID, WebFetchHttpConfig, WebFetchHttpPlugin,
    WebRuntimePlugin,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::{error::Error, time::Duration};
use support::lookup_service;
use tokio::runtime::Handle;
use web_contracts::WebRuntime;

fn config() -> WebFetchHttpConfig {
    WebFetchHttpConfig {
        limits: HttpFetchLimits {
            max_response_bytes: 1024,
            max_body_chars: 512,
            timeout: Duration::from_secs(5),
            max_redirects: 2,
            user_agent: "codeagent-test/0.1",
        },
    }
}

#[tokio::test]
async fn fetch_provider_plugin_registers_into_the_web_seam() -> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    context
        .spawn(PreparedPlugin::prepare(WebRuntimePlugin, ())?)
        .await?;

    let fiber = context
        .spawn(PreparedPlugin::prepare(WebFetchHttpPlugin, config())?)
        .await?;

    let web = lookup_service::<WebRuntime>(&context)?;
    let providers = web.list_providers();
    assert_eq!(providers.fetch.len(), 1);
    assert_eq!(providers.fetch[0].id, LOCAL_FETCH_PROVIDER_ID);

    fiber.dispose().await?;
    let web = lookup_service::<WebRuntime>(&context)?;
    assert!(
        web.list_providers().fetch.is_empty(),
        "disposing the provider fiber must unregister it"
    );
    Ok(())
}
