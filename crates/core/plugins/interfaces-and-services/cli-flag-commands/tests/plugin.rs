//! Registered version and help commands in a real CLI runtime.

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_flag_commands::{Factory, FlagCommandGroupPlugin, FlagGroupConfig};
use cordis_plugin_sdk::{Context, Runtime};

async fn with_framework(root: &Context) {
    let (exit, _) = AppExit::channel();
    let (_, ready) = ReadyController::channel();
    root.plugin(
        CmdlineHostPlugin,
        CmdlineHostConfig::new(Vec::new(), exit, ready),
    )
    .await
    .unwrap();
    root.plugin(
        CliPlugin,
        CliConfig::new(Output::new(std::io::sink(), std::io::sink())),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn sdv_flag_group_injection() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let registry = root.get::<CommandRegistry>().unwrap();
    assert!(
        registry
            .call(|registry, _| registry.list().is_empty())
            .unwrap()
    );
    let flag = Factory
        .activate(
            &root,
            FlagCommandGroupPlugin,
            FlagGroupConfig::new("CodeAgent", "1.2.3"),
        )
        .await
        .unwrap();
    let ids = registry
        .call(|registry, _| {
            registry
                .list()
                .into_iter()
                .map(|spec| spec.id)
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(ids, ["flag.help", "flag.version"]);
    flag.deactivate().await.unwrap();
    assert!(
        registry
            .call(|registry, _| registry.list().is_empty())
            .unwrap()
    );
}

#[tokio::test]
async fn sdv_version_aliases() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let _flag = Factory
        .activate(
            &root,
            FlagCommandGroupPlugin,
            FlagGroupConfig::new("CodeAgent", "1.2.3"),
        )
        .await
        .unwrap();
    let registry = root.get::<CommandRegistry>().unwrap();
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    for spelling in ["--version", "-v", "-V"] {
        let intent = InvocationParser::parse(&[spelling.into()], &specs, OutputFormat::Text)
            .unwrap()
            .intent;
        let command = registry
            .call(|registry, _| registry.find(&intent.id))
            .unwrap()
            .unwrap();
        let result = command.execute(&root, &intent).await.unwrap();
        assert_eq!(result.display, "1.2.3 (CodeAgent)");
        assert_eq!(
            result.data,
            serde_json::json!({"version": "1.2.3", "product": "CodeAgent"})
        );
    }
}

#[tokio::test]
async fn sdv_help_aliases() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let _flag = Factory
        .activate(
            &root,
            FlagCommandGroupPlugin,
            FlagGroupConfig::new("CodeAgent", "1.2.3"),
        )
        .await
        .unwrap();
    let registry = root.get::<CommandRegistry>().unwrap();
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    let mut displays = Vec::new();
    for spelling in ["--help", "-h"] {
        let intent = InvocationParser::parse(&[spelling.into()], &specs, OutputFormat::Text)
            .unwrap()
            .intent;
        let command = registry
            .call(|registry, _| registry.find(&intent.id))
            .unwrap()
            .unwrap();
        let result = command.execute(&root, &intent).await.unwrap();
        assert!(result.display.contains("--output-format <text|json>"));
        assert!(result.display.contains("--help"));
        assert!(result.display.contains("--version"));
        assert!(result.display.contains("--settings <file|json>"));
        assert!(result.display.contains("--setting-sources <list>"));
        assert_eq!(result.data["launch_options"][0]["name"], "settings");
        assert!(!result.display.contains("sessions"));
        assert!(!result.display.contains("acp"));
        assert_eq!(result.data["commands"].as_array().unwrap().len(), 2);
        displays.push(result.display);
    }
    assert_eq!(displays[0], displays[1]);
}
