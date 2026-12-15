//! Registered version and help commands in a real CLI runtime.

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_flag_commands::{
    Factory, FlagCommandGroupPlugin, FlagGroupConfig, HealthCheckBackend, HealthCheckHostPlugin,
    HealthCheckRun,
};
use cordis_plugin_sdk::{Context, Runtime};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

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
    assert_eq!(ids, ["flag.health_check", "flag.help", "flag.version"]);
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
        assert!(result.display.contains("--health-check"));
        assert!(!result.display.contains("sessions"));
        assert!(!result.display.contains("acp"));
        assert_eq!(result.data["commands"].as_array().unwrap().len(), 3);
        displays.push(result.display);
    }
    assert_eq!(displays[0], displays[1]);
}


struct Probe(AtomicBool);

impl HealthCheckBackend for Probe {
    fn check(&self) -> HealthCheckRun {
        self.0.store(true, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

struct FailingProbe;

impl HealthCheckBackend for FailingProbe {
    fn check(&self) -> HealthCheckRun {
        Box::pin(async { Err(std::io::Error::other("probe failed")) })
    }
}

#[tokio::test]
async fn sdv_health_check_runs_the_host_probe() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    let probe = Arc::new(Probe(AtomicBool::new(false)));
    root.plugin(HealthCheckHostPlugin, probe.clone() as Arc<dyn HealthCheckBackend>)
        .await
        .unwrap();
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
    let intent = InvocationParser::parse(&["--health-check".into()], &specs, OutputFormat::Text)
        .unwrap()
        .intent;
    assert_eq!(intent.id, "flag.health_check");
    let command = registry
        .call(|registry, _| registry.find(&intent.id))
        .unwrap()
        .unwrap();
    let result = command.execute(&root, &intent).await.unwrap();
    assert_eq!(result.display, "OK");
    assert_eq!(result.data, serde_json::json!({"healthy": true}));
    assert!(probe.0.load(Ordering::SeqCst));
}

#[tokio::test]
async fn sdv_health_check_reports_a_failing_probe() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    with_framework(&root).await;
    root.plugin(HealthCheckHostPlugin, Arc::new(FailingProbe) as Arc<dyn HealthCheckBackend>)
        .await
        .unwrap();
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
    let intent = InvocationParser::parse(&["--health-check".into()], &specs, OutputFormat::Text)
        .unwrap()
        .intent;
    let command = registry
        .call(|registry, _| registry.find(&intent.id))
        .unwrap()
        .unwrap();
    let error = command.execute(&root, &intent).await.unwrap_err();
    assert!(error.to_string().contains("probe failed"), "{error}");
}

#[tokio::test]
async fn sdv_health_check_without_host_port_fails() {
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
    let intent = InvocationParser::parse(&["--health-check".into()], &specs, OutputFormat::Text)
        .unwrap()
        .intent;
    let command = registry
        .call(|registry, _| registry.find(&intent.id))
        .unwrap()
        .unwrap();
    let error = command.execute(&root, &intent).await.unwrap_err();
    assert!(error.to_string().contains("unavailable"), "{error}");
}
