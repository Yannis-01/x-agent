//! Run with: cargo run -p cordis-rs --features loader --example typed_loader
#[cfg(feature = "loader")]
#[path = "typed_loader/plugin.rs"]
mod plugin;
#[cfg(feature = "loader")]
#[path = "typed_loader/services.rs"]
mod services;

#[cfg(feature = "loader")]
fn resolve(
    entry: &cordis_rs::loader::LoadEntry<serde_json::Value>,
) -> Result<cordis_rs::loader::PreparedLoad, cordis_rs::loader::ResolveError> {
    use cordis_rs::{
        loader::PreparedLoad,
        sdk::validation::{ConfigSchema, ValidationError, ValidationIssue},
    };
    use serde_json::Value;
    fn issue(field: &str) -> ValidationError {
        ValidationError::new([
            ValidationIssue::new("required value has the wrong type").at([field.into()])
        ])
    }
    // These definitions are already compiled into the host. This is not a
    // dynamic Rust library loader or a JavaScript shape detector.
    match entry.plugin_key() {
        "greeting" => {
            let schema = ConfigSchema::new(|value: Value| {
                value
                    .get("prefix")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| issue("prefix"))
            });
            Ok(PreparedLoad::new(
                schema.prepare(plugin::GreetingPlugin, entry.config().clone())?,
            ))
        }
        "sequence" => {
            let schema = ConfigSchema::new(|value: Value| {
                value
                    .get("start")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| issue("start"))
            });
            Ok(PreparedLoad::new(
                schema.prepare(plugin::SequencePlugin, entry.config().clone())?,
            ))
        }
        key => Err(std::io::Error::other(format!("unknown compiled plugin: {key}")).into()),
    }
}

#[cfg(feature = "loader")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use cordis_rs::{
        FiberState, PluginRunContext, PreparedPlugin, Runtime,
        loader::{EntrySpec, LoadOutcome, LoadPlanBuilder},
        sdk::FunctionPlugin,
    };
    use std::sync::Arc;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let mut builder = LoadPlanBuilder::new();
    builder.add_entry(
        builder.root(),
        EntrySpec::new("greeting", serde_json::json!({"prefix":"你好"})),
    )?;
    builder.add_entry(
        builder.root(),
        EntrySpec::new("sequence", serde_json::json!({"start":10})),
    )?;
    let plan = Arc::new(builder.build());
    let parent = FunctionPlugin::new(
        "typed-loader-owner",
        move |scope: PluginRunContext, _: Arc<()>| {
            let plan = plan.clone();
            async move {
                let outcomes = plan.execute_owned(&scope, resolve).await;
                let all_active = outcomes.iter().all(|entry| {
                    matches!(&entry.outcome, LoadOutcome::Mounted(handle) if handle.state().state == FiberState::Active)
                });
                if !all_active {
                    return Err(std::io::Error::other("a configured plugin did not start"));
                }
                // The parent remains responsible after this result vector is dropped.
                Ok(())
            }
        },
    );
    let parent = root.spawn(PreparedPlugin::prepare(parent, ())?).await?;
    assert_eq!(parent.state().state, FiberState::Active);
    let greeting = root
        .service_ref::<services::Greeting>()?
        .call(|value, _| value.greet("CodeAgent"))?;
    let number = root
        .service_ref::<services::Sequence>()?
        .call(|value, _| value.next())?;
    println!("{greeting}；编号 {number}");
    assert_eq!(number, 10);
    assert_eq!(root.registry().len(), 3);
    parent.dispose().await?;
    assert!(root.registry().is_empty());
    assert!(root.lookup_service::<services::Greeting>().is_err());
    assert!(root.lookup_service::<services::Sequence>().is_err());
    Ok(())
}

#[cfg(not(feature = "loader"))]
fn main() {
    eprintln!("Use --features loader --example typed_loader");
    std::process::exit(2);
}
