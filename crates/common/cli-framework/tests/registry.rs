//! Registrations, routing and revocation in the CLI framework.

mod support;

use std::{io, sync::Arc};

use cli_framework::{InvocationParser, OutputFormat};
use cmdline_contracts::{
    CommandGroupService, CommandRegistry, CommandSpec, HelpScope, OptionSpec, OptionValue,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceGroup, Runtime, Service};
use support::{Echo, GroupPlugin, inspect, parse, register_with_scope, registry, root_help};

#[test]
fn root_help_keeps_default_command_documentation_without_parsing_its_arguments() {
    let fallback = CommandSpec::fallback("terminal", "Open UI (--standalone uses a private host)");
    let specs = [root_help(), fallback.clone()];
    let help = InvocationParser::parse(&["--help".into()], &specs, OutputFormat::Text)
        .unwrap()
        .intent
        .help
        .unwrap();
    assert!(help.commands.contains(&fallback));
    let args = ["--standalone", "--unknown-client-option", "prompt"].map(Into::into);
    let parsed = InvocationParser::parse(&args, &specs, OutputFormat::Text).unwrap();
    assert_eq!(parsed.intent.id, "terminal");
    assert_eq!(&*parsed.intent.raw_args, &args);
}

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

/// SDV for a parent path without an executable child.
#[tokio::test]
async fn sdv_missing_child_requires_an_explicit_help_request() {
    let specs = [
        inspect(),
        root_help(),
        CommandSpec::flag("test.version", &["--version"], "Version").as_version(),
    ];
    for parent in ["inspect", "look"] {
        let error =
            InvocationParser::parse(&[parent.into()], &specs, OutputFormat::Text).unwrap_err();
        assert!(error.error.0.contains("Usage: codeagent inspect <COMMAND>"));
        let help = InvocationParser::parse(
            &[parent.into(), "--help".into()],
            &specs,
            OutputFormat::Text,
        )
        .unwrap();
        assert_eq!(
            help.intent.help.unwrap().scope,
            HelpScope::Command(vec!["inspect".into()])
        );
    }
    let error =
        InvocationParser::parse(&["--output-format=json".into()], &specs, OutputFormat::Text)
            .unwrap_err();
    assert_eq!(error.format, OutputFormat::Json);
    assert_eq!(error.error.0, "no command selected");
    let error = InvocationParser::parse(
        &["--version".into(), "inspect".into()],
        &specs,
        OutputFormat::Text,
    )
    .unwrap_err();
    assert!(error.error.0.contains("missing subcommand"));
}

/// SDV for a registered business ID matching the name of a global option.
#[tokio::test]
async fn sdv_flag_command_id_is_separate_from_clap_arguments() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let _provider = registry(&root).await;
    let _group = root
        .plugin(
            GroupPlugin,
            vec![
                CommandSpec::flag("output-format", &["--demo"], "Demo"),
                CommandSpec::flag("test.version", &["--version"], "Version").as_version(),
                root_help(),
            ],
        )
        .await
        .unwrap();
    let result = parse(&root, &["--output-format=json", "--demo"]).unwrap();
    assert_eq!(result.format, OutputFormat::Json);
    assert_eq!(result.intent.id, "output-format");
    assert_eq!(
        parse(&root, &["--version"]).unwrap().intent.id,
        "test.version"
    );
    assert!(parse(&root, &["--help"]).unwrap().intent.help.is_some());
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

struct RegistrationScope(ResourceGroup);

impl Service for RegistrationScope {
    const NAME: &'static str = "test-cli-registration-scope";
}

struct ScopedGroup;

impl Plugin for ScopedGroup {
    type Config = ();
    type Input = ();
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test-cli-scoped-group"
    }

    fn prepare(&self, _: ()) -> io::Result<()> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let scope = register_with_scope(&ctx, vec![inspect()], Echo)?;
        ctx.provide(Arc::new(RegistrationScope(scope)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// SDV for withdrawing a registration while its provider is still active.
#[tokio::test]
async fn sdv_closing_only_the_registration_scope_rejects_cached_entries() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let registry = registry(&root).await;
    let provider = root.plugin(ScopedGroup, ()).await.unwrap();
    let entry = registry
        .call(|registry, _| registry.find("test.inspect"))
        .unwrap()
        .unwrap();
    let intent = parse(&root, &["inspect", "show", "x"]).unwrap().intent;
    assert!(entry.execute(&root, &intent).await.is_ok());
    root.get::<RegistrationScope>()
        .unwrap()
        .trace(root.clone())
        .call_async(|scope, _| async move { scope.0.close().await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        provider.state().state,
        cordis_plugin_sdk::FiberState::Active
    );
    assert!(
        registry
            .call(|registry, _| registry.list().is_empty())
            .unwrap()
    );
    assert!(entry.validate(&root, &intent).is_err());
    assert!(entry.execute(&root, &intent).await.is_err());
}

#[tokio::test]
async fn sdv_root_flag_can_carry_one_value() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let registry = registry(&root).await;
    let print = CommandSpec::flag("test.print", &["--print", "-p"], "Print a reply")
        .with_positional("prompt", "The prompt", true);
    let _group = root.plugin(GroupPlugin, vec![print]).await.unwrap();
    for args in [["-p", "hello"], ["--print", "hello"]] {
        let parsed = parse(&root, &args).unwrap();
        assert_eq!(parsed.intent.id, "test.print");
        assert_eq!(parsed.intent.positionals["prompt"], "hello");
    }
    assert!(parse(&root, &["-p"]).is_err());
}

#[tokio::test]
async fn sdv_valued_root_flag_reads_its_options() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let _registry = registry(&root).await;
    let mut print = CommandSpec::flag("test.print", &["--print"], "Print a reply").with_positional(
        "prompt",
        "The prompt",
        true,
    );
    print.options = vec![
        OptionSpec {
            name: "model".into(),
            description: "Model".into(),
            takes_value: true,
        },
        OptionSpec {
            name: "verbose".into(),
            description: "Verbose".into(),
            takes_value: false,
        },
    ];
    let _group = root.plugin(GroupPlugin, vec![print]).await.unwrap();
    let parsed = parse(
        &root,
        &["--print", "hello", "--model", "acme/one", "--verbose"],
    )
    .unwrap();
    assert_eq!(parsed.intent.positionals["prompt"], "hello");
    assert_eq!(
        parsed.intent.options["model"],
        OptionValue::Text("acme/one".into())
    );
    assert_eq!(parsed.intent.options["verbose"], OptionValue::Present);
    let parsed = parse(&root, &["--print", "hello"]).unwrap();
    assert!(parsed.intent.options.is_empty());
}
