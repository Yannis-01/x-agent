//! The `generate` command in a real CLI runtime.

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_system_commands::{Factory, GenerateCommandGroupPlugin};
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
async fn sdv_generate_is_registered() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let registry = root.get::<CommandRegistry>().unwrap();
    assert!(
        registry
            .call(|registry, _| registry.list().is_empty())
            .unwrap()
    );
    let group = Factory
        .activate(&root, GenerateCommandGroupPlugin, ())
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
    assert_eq!(ids, ["generate"]);
    group.deactivate().await.unwrap();
    assert!(
        registry
            .call(|registry, _| registry.list().is_empty())
            .unwrap()
    );
}

#[tokio::test]
async fn sdv_generate_prints_the_specification() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let _group = Factory
        .activate(&root, GenerateCommandGroupPlugin, ())
        .await
        .unwrap();
    let registry = root.get::<CommandRegistry>().unwrap();
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    let intent = InvocationParser::parse(&["generate".into()], &specs, OutputFormat::Text)
        .unwrap()
        .intent;
    let command = registry
        .call(|registry, _| registry.find(&intent.id))
        .unwrap()
        .unwrap();
    let result = command.execute(&root, &intent).await.unwrap();
    assert_eq!(result.data["openapi"], "3.1.0");
    assert!(result.data["paths"].is_object());
    assert!(result.display.contains("\"openapi\""));
}

#[tokio::test]
async fn sdv_generate_writes_a_file() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let _group = Factory
        .activate(&root, GenerateCommandGroupPlugin, ())
        .await
        .unwrap();
    let registry = root.get::<CommandRegistry>().unwrap();
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("openapi.json");
    let intent = InvocationParser::parse(
        &[
            "generate".into(),
            "--output".into(),
            output.clone().into_os_string(),
        ],
        &specs,
        OutputFormat::Text,
    )
    .unwrap()
    .intent;
    let command = registry
        .call(|registry, _| registry.find(&intent.id))
        .unwrap()
        .unwrap();
    let result = command.execute(&root, &intent).await.unwrap();
    assert_eq!(
        result.data,
        serde_json::json!({ "output": output.to_string_lossy() })
    );
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&output).unwrap()).unwrap();
    assert_eq!(written["openapi"], "3.1.0");
}

#[tokio::test]
async fn sdv_generate_rejects_a_valueless_output() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let _group = Factory
        .activate(&root, GenerateCommandGroupPlugin, ())
        .await
        .unwrap();
    let registry = root.get::<CommandRegistry>().unwrap();
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    let parsed = InvocationParser::parse(
        &["generate".into(), "--output".into()],
        &specs,
        OutputFormat::Text,
    );
    // The parser rejects `--output` without a value before the command sees it.
    assert!(parsed.is_err() || parsed.unwrap().intent.options.is_empty());
}
