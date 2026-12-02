//! Registrations, routing and revocation in the CLI framework.

mod support;

use cli_framework::{InvocationParser, OutputFormat};
use cmdline_contracts::{CommandGroupService, CommandSpec, HelpScope};
use cordis_plugin_sdk::Runtime;
use support::{GroupPlugin, inspect, parse, registry, root_help};

#[tokio::test]
async fn sdv_dynamic_help_and_parse() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let _provider = registry(&root).await;
    let _group = root
        .plugin(GroupPlugin, vec![inspect(), root_help()])
        .await
        .unwrap();
    let help = parse(&root, &["inspect", "--help"]).unwrap().intent;
    let help = help.help.unwrap();
    assert_eq!(help.scope, HelpScope::Command(vec!["inspect".into()]));
    assert!(
        help.commands
            .iter()
            .any(|spec| spec.id == "test.inspect" && spec.positionals[0].name == "item")
    );
    let invocation = parse(&root, &["inspect", "show", "--", "-h"]).unwrap();
    assert_eq!(invocation.intent.positionals["item"], "-h");
}

#[tokio::test]
async fn sdv_registered_routes_and_aliases() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let _provider = registry(&root).await;
    let _group = root.plugin(GroupPlugin, vec![inspect()]).await.unwrap();
    for parent in ["inspect", "look"] {
        let parsed = parse(&root, &[parent, "show", "x"]).unwrap();
        assert_eq!(parsed.intent.id, "test.inspect");
        assert_eq!(parsed.intent.positionals["item"], "x");
    }
}

#[tokio::test]
async fn sdv_unknown_child() {
    let result = InvocationParser::parse(
        &["inspect".into(), "shwo".into(), "x".into()],
        &[inspect()],
        OutputFormat::Text,
    )
    .unwrap_err();
    assert!(
        result
            .error
            .to_string()
            .contains("Usage: codeagent inspect")
    );
}

#[tokio::test]
async fn sdv_registry_conflict() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let _provider = registry(&root).await;
    let _first = root.plugin(GroupPlugin, vec![inspect()]).await.unwrap();
    let duplicate = CommandSpec::subcommand("test.duplicate", &["other", "read"], "Other")
        .with_parent_alias("look");
    let extra = CommandSpec::flag("test.extra", &["--extra"], "Extra");
    let result = root.plugin(GroupPlugin, vec![extra, duplicate]).await;
    if let Ok(handle) = result {
        assert_ne!(handle.state().state, cordis_plugin_sdk::FiberState::Active);
    }
    let parsed = parse(&root, &["look", "show", "x"]).unwrap();
    assert_eq!(parsed.intent.id, "test.inspect");
    assert!(parse(&root, &["--extra"]).is_err());
}

#[tokio::test]
async fn sdv_group_revocation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let registry = registry(&root).await;
    let group = root.plugin(GroupPlugin, vec![inspect()]).await.unwrap();
    let entry = registry
        .call(|api, _| api.find("test.inspect"))
        .unwrap()
        .unwrap();
    let intent = parse(&root, &["inspect", "show", "x"]).unwrap().intent;
    assert!(entry.execute(&root, &intent).await.is_ok());
    group.dispose().await.unwrap();
    assert!(
        registry
            .call(|api, _| api.find("test.inspect"))
            .unwrap()
            .is_none()
    );
    assert!(entry.execute(&root, &intent).await.is_err());
    assert!(root.get::<CommandGroupService>().is_err());
}
