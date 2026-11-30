use cordis_rs::{
    PluginRunContext, PreparedPlugin, Runtime,
    sdk::{
        FunctionPlugin,
        environment::{Environment, EnvironmentBuilder, EnvironmentError, EnvironmentLimits},
    },
};
use std::{convert::Infallible, sync::Arc};
#[path = "support/environment_files.rs"]
mod files;

#[test]
fn snapshots_are_immutable_and_debug_does_not_disclose_names_or_values() {
    let original =
        Environment::from_pairs([("SECRET_NAME", "secret-value"), ("EMPTY", "")]).unwrap();
    let changed = original.overlay(&Environment::from_pairs([("SECRET_NAME", "changed")]).unwrap());
    assert_eq!(original.get("SECRET_NAME"), Some("secret-value"));
    assert_eq!(changed.get("SECRET_NAME"), Some("changed"));
    assert!(original.contains_key("EMPTY"));
    assert_eq!(original.len(), 2);
    assert!(!original.is_empty());
    let debug = format!("{original:?}");
    assert!(!debug.contains("SECRET_NAME"));
    assert!(!debug.contains("secret-value"));
    assert!(matches!(
        Environment::from_pairs([("A=B", "value")]),
        Err(EnvironmentError::InvalidKey)
    ));
    assert!(matches!(
        Environment::from_pairs([("A", "nul\0value")]),
        Err(EnvironmentError::InvalidValue)
    ));
}

#[test]
fn dotenv_supports_empty_values_comments_quotes_multiline_and_double_quote_escapes() {
    let mut builder = EnvironmentBuilder::new(Environment::default());
    builder.add_dotenv("\u{feff}EMPTY=\r\nSINGLE='value # keep'\nDOUBLE=\"a\\nb\\rc\"\nTICK=`one\ntwo`\nexport URL=https://example.test#comment\nCOLON: yes\n").unwrap();
    let env = builder.finish().unwrap();
    assert_eq!(env.get("EMPTY"), Some(""));
    assert_eq!(env.get("SINGLE"), Some("value # keep"));
    assert_eq!(env.get("DOUBLE"), Some("a\nb\rc"));
    assert_eq!(env.get("TICK"), Some("one\ntwo"));
    assert_eq!(env.get("URL"), Some("https://example.test"));
    assert_eq!(env.get("COLON"), Some("yes"));
}

#[test]
fn file_layers_expand_in_first_declaration_order_and_process_empty_values_win() {
    let mut builder = EnvironmentBuilder::new(
        Environment::from_pairs([("HOST", "host"), ("EMPTY", "")]).unwrap(),
    );
    builder.add_dotenv("FIRST=$LATER\nLATER=late\nHOST=file\nEMPTY=file\nBACK=$LATER\nSELF=${SELF:-fallback}\n").unwrap();
    builder.add_dotenv("LATER=latest\nREF=$HOST\n").unwrap();
    let env = builder.finish().unwrap();
    assert_eq!(env.get("FIRST"), Some(""));
    assert_eq!(env.get("BACK"), Some("latest"));
    assert_eq!(env.get("SELF"), Some("fallback"));
    assert_eq!(env.get("HOST"), Some("host"));
    assert_eq!(env.get("EMPTY"), Some(""));
    assert_eq!(env.get("REF"), Some("host"));
}

#[test]
fn expansion_is_bounded_and_replacement_values_are_literal_strings() {
    let env = Environment::from_pairs([("A", "value"), ("EMPTY", ""), ("LITERAL", "$&")]).unwrap();
    assert_eq!(
        env.expand("${MISSING:-${A}}/${EMPTY:-fallback}/${A:+yes}/\\$A")
            .unwrap(),
        "value/fallback/yes/$A"
    );
    assert_eq!(env.expand("$LITERAL").unwrap(), "$&");
    let mut builder = EnvironmentBuilder::new(env).limits(EnvironmentLimits {
        max_expansions: 1,
        ..EnvironmentLimits::default()
    });
    builder.add_dotenv("ONE=$A\nTWO=$A\n").unwrap();
    assert!(matches!(
        builder.finish(),
        Err(EnvironmentError::ExpansionLimit)
    ));
    let mut builder = EnvironmentBuilder::new(Environment::default()).limits(EnvironmentLimits {
        max_total_bytes: 12,
        ..EnvironmentLimits::default()
    });
    builder.add_dotenv("A=1234567890\nB=$A\n").unwrap();
    assert!(matches!(
        builder.finish(),
        Err(EnvironmentError::ExpansionLimit)
    ));
}

#[test]
fn a_failed_addition_does_not_keep_partial_variables() {
    let mut builder = EnvironmentBuilder::new(Environment::default()).limits(EnvironmentLimits {
        max_entries: 2,
        max_input_bytes: 64,
        ..EnvironmentLimits::default()
    });
    builder.add_dotenv("A=kept").unwrap();
    assert!(matches!(
        builder.add_dotenv("B=partial\nC=too-many"),
        Err(EnvironmentError::EntryLimit)
    ));
    assert!(matches!(
        builder.add_dotenv("B=nul\0value"),
        Err(EnvironmentError::InvalidValue)
    ));
    assert!(matches!(
        builder.add_dotenv(&"X".repeat(65)),
        Err(EnvironmentError::InputLimit)
    ));
    let env = builder.finish().unwrap();
    assert_eq!(env.len(), 1);
    assert_eq!(env.get("A"), Some("kept"));
}

#[test]
fn standard_file_order_missing_files_and_read_failure_are_explicit() {
    let directory = files::Directory::new();
    for (file, value) in [
        (".env", "A=base\nB=$A"),
        (".env.local", "A=local"),
        (".env.production", "A=production"),
        (".env.production.local", "A=final"),
    ] {
        directory.write(file, value);
    }
    let mut builder = EnvironmentBuilder::new(Environment::default());
    builder
        .load_dotenv_files(directory.path(), "production")
        .unwrap();
    let env = builder.finish().unwrap();
    assert_eq!(env.get("A"), Some("final"));
    assert_eq!(env.get("B"), Some("final"));
    let empty = files::Directory::new();
    let mut builder = EnvironmentBuilder::new(env);
    builder
        .load_dotenv_files(empty.path(), "development")
        .unwrap();
    empty.write(".env", "A=should-not-commit");
    empty.write(".env.local", [0xff]);
    assert!(matches!(
        builder.load_dotenv_files(empty.path(), "development"),
        Err(EnvironmentError::Read { .. })
    ));
    assert!(matches!(
        builder.load_dotenv_files(empty.path(), "../outside"),
        Err(EnvironmentError::InvalidMode)
    ));
    assert_eq!(builder.finish().unwrap().get("A"), Some("final"));
}

#[tokio::test]
async fn environment_services_are_isolated_and_old_references_expire_after_unload() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let realm = root.new_realm::<Environment>();
    let other = root.with_realm::<Environment>(realm).unwrap();
    async fn publish(context: &cordis_rs::Context, value: &'static str) -> cordis_rs::FiberHandle {
        context
            .spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new(
                        "environment",
                        move |scope: PluginRunContext, _: Arc<()>| async move {
                            scope
                                .provide(Arc::new(
                                    Environment::from_pairs([("TEAM", value)]).unwrap(),
                                ))
                                .unwrap();
                            Ok::<_, Infallible>(())
                        },
                    ),
                    (),
                )
                .unwrap(),
            )
            .await
            .unwrap()
    }
    let first = publish(&root, "first").await;
    let second = publish(&other, "second").await;
    let reference = root.get::<Environment>().unwrap();
    assert_eq!(
        reference
            .call(|env, _| env.get("TEAM").unwrap().to_owned())
            .unwrap(),
        "first"
    );
    assert_eq!(
        other
            .get::<Environment>()
            .unwrap()
            .call(|env, _| env.get("TEAM").unwrap().to_owned())
            .unwrap(),
        "second"
    );
    first.dispose().await.unwrap();
    assert!(reference.call(|_, _| ()).is_err());
    assert!(other.get::<Environment>().unwrap().call(|_, _| ()).is_ok());
    second.dispose().await.unwrap();
}

#[test]
fn child_environment_probe() {
    if std::env::var("CORDIS_ENV_CHILD_PROBE").as_deref() == Ok("1") {
        assert_eq!(
            std::env::var("CORDIS_ENV_CHILD_VALUE").unwrap(),
            "only-in-child"
        );
        println!("CORDIS_ENV_CHILD_ASSERTION_EXECUTED");
    }
}
#[test]
fn a_snapshot_can_configure_a_child_without_changing_the_host() {
    let previous = std::env::var_os("CORDIS_ENV_CHILD_VALUE");
    let env = Environment::from_pairs([
        ("CORDIS_ENV_CHILD_VALUE", "only-in-child"),
        ("CORDIS_ENV_CHILD_PROBE", "1"),
    ])
    .unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_environment_probe", "--nocapture"])
        .envs(env.iter())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("CORDIS_ENV_CHILD_ASSERTION_EXECUTED")
    );
    assert_eq!(std::env::var_os("CORDIS_ENV_CHILD_VALUE"), previous);
}

#[path = "support/subprocess.rs"]
mod subprocess;
#[test]
fn malformed_braced_templates_are_scanned_once_within_the_input_budget() {
    const MARKER: &str = "CORDIS_TEMPLATE_SCAN_CHILD";
    if std::env::var_os(MARKER).is_none() {
        subprocess::run(
            "malformed_braced_templates_are_scanned_once_within_the_input_budget",
            MARKER,
        );
        return;
    }
    println!("CORDIS_SUBPROCESS_EXECUTED");
    let input = "${".repeat(200_000);
    assert_eq!(Environment::default().expand(&input).unwrap(), input);
}
