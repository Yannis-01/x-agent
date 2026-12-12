//! 通过真实运行时装载插件，检验两个工具的注册与退役时的撤销。

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_tool_web::{ToolWebConfig, ToolWebPlugin};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::error::Error;
use support::lookup_service;
use tool_execution_contracts::*;

fn registration(source: &str) -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new(source).expect("valid tool source"),
    )
}

#[tokio::test]
async fn web_tools_register_and_withdraw_with_the_plugin_fiber() -> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let authority = support::mount_runtime(&context).await?;
    context
        .spawn(PreparedPlugin::prepare(
            codeagent_plugin_web_fetch_http::WebRuntimePlugin,
            (),
        )?)
        .await?;
    let fiber = context
        .spawn(PreparedPlugin::prepare(
            ToolWebPlugin,
            ToolWebConfig {
                scope: authority.root_scope(),
                fetch: registration("codeagent/tool/web-fetch"),
                search: registration("codeagent/tool/web-search"),
            },
        )?)
        .await?;
    let service = lookup_service::<ToolRuntimeService>(&context)?;
    let access = ToolAccessPolicy::new(
        authority
            .caller("caller".into(), "session".into(), vec![])
            .expect("caller"),
        authority.root_scope(),
        None,
        Default::default(),
    )?;

    for name in ["WebFetch", "WebSearch"] {
        match service.lookup(&ToolName::new(name)?, &access) {
            Ok(Some(found)) => assert_eq!(found.schema.name.as_str(), name),
            Ok(None) => panic!("{name} was not registered"),
            Err(error) => panic!("lookup {name}: {error}"),
        }
    }

    fiber.dispose().await?;
    for name in ["WebFetch", "WebSearch"] {
        let found = service.lookup(&ToolName::new(name)?, &access)?;
        assert!(found.is_none(), "{name} outlived its plugin");
    }
    Ok(())
}
