use cordis_rs::{
    FiberState, InjectSpec, Plugin, PluginRunContext, PreparationError, PreparedPlugin, Runtime,
    Service, UpdatePreparationError,
    sdk::FunctionPlugin,
    sdk::validation::{
        ConfigPrepareError, ConfigSchema, PathSegment, ValidationError, ValidationFailure,
        ValidationIssue,
    },
};
use std::{
    convert::Infallible,
    error::Error,
    io,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

fn invalid(message: &str) -> ValidationError {
    ValidationError::new([ValidationIssue::new(message).at(["port".into()])])
}
fn schema() -> ConfigSchema<i32, u32> {
    ConfigSchema::new(|input| {
        if input > 0 {
            Ok(input as u32)
        } else {
            Err(invalid("must be positive"))
        }
    })
}

struct Value(u32);
impl Service for Value {
    const NAME: &'static str = "config-validation.value";
}
struct Configured {
    prepared: Arc<AtomicUsize>,
    applied: Arc<Mutex<Vec<u32>>>,
}
impl Plugin for Configured {
    type Config = u32;
    type Input = u32;
    type PrepareError = io::Error;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "validated-plugin"
    }
    fn prepare(&self, config: u32) -> Result<u32, io::Error> {
        self.prepared.fetch_add(1, Ordering::SeqCst);
        if config == 13 {
            Err(io::Error::other("plugin-specific failure"))
        } else {
            Ok(config)
        }
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, input: &u32) -> Result<(), Infallible> {
        scope.provide(Arc::new(Value(*input))).unwrap();
        self.applied.lock().unwrap().push(*input);
        Ok(())
    }
}

#[test]
fn error_keeps_order_duplicate_issues_and_exact_structured_paths() {
    let path = vec![
        PathSegment::from("model.list"),
        0_usize.into(),
        "温度".into(),
    ];
    let issue = ValidationIssue::new("out of range").at(path.clone());
    let error = ValidationError::new([ValidationIssue::new("root"), issue.clone(), issue]);
    assert_eq!(error.issues()[1].path, path);
    assert_eq!(error.issues().len(), 3);
    assert_eq!(
        error.to_string(),
        "invalid config:\n  - root\n  - out of range (at model.list.0.温度)\n  - out of range (at model.list.0.温度)"
    );
    assert_eq!(error.clone(), error);
    assert_eq!(ValidationError::new([]).to_string(), "invalid config:\n");
    assert_eq!(
        ValidationError::new([ValidationIssue::new("root").at([])]).to_string(),
        "invalid config:\n  - root"
    );
}

#[test]
fn schema_can_be_shared_without_requiring_local_input_or_output_to_be_send() {
    fn shared<T: Send + Sync>(_: &T) {}
    let schema = ConfigSchema::new(|value: Rc<u32>| Ok(value));
    shared(&schema);
    let value = Rc::new(7);
    let output = schema.clone().validate(value.clone()).unwrap();
    assert!(Rc::ptr_eq(&value, &output));
}

#[test]
fn invalid_configuration_does_not_run_plugin_preparation_and_transforms_preserve_identity() {
    let prepared = Arc::new(AtomicUsize::new(0));
    let plugin = Configured {
        prepared: prepared.clone(),
        applied: Arc::default(),
    };
    let identity = plugin.identity();
    let Err(error) = schema().prepare(plugin, 0) else {
        panic!("expected invalid config")
    };
    assert!(matches!(
        error,
        ConfigPrepareError::Validation(ValidationFailure::Issues(_))
    ));
    assert!(error.to_string().contains("must be positive (at port)"));
    let issues = error
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<ValidationError>()
        .unwrap();
    assert_eq!(issues.issues()[0].message, "must be positive");
    assert_eq!(prepared.load(Ordering::SeqCst), 0);
    let plugin = Configured {
        prepared: prepared.clone(),
        applied: Arc::default(),
    };
    let result = schema().prepare(plugin, 42).unwrap();
    assert_eq!(result.identity(), identity);
    assert_eq!(prepared.load(Ordering::SeqCst), 1);
}

#[test]
fn original_prepare_errors_remain_available_through_the_source_chain() {
    let plugin = Configured {
        prepared: Arc::default(),
        applied: Arc::default(),
    };
    let error = match schema().prepare(plugin, 13) {
        Err(error) => error,
        Ok(_) => panic!("expected plugin failure"),
    };
    assert!(matches!(
        error,
        ConfigPrepareError::Preparation(PreparationError::Configuration(_))
    ));
    let native = error.source().unwrap();
    assert_eq!(
        native
            .source()
            .unwrap()
            .downcast_ref::<io::Error>()
            .unwrap()
            .to_string(),
        "plugin-specific failure"
    );
}

#[test]
fn a_validator_panic_is_reported_before_native_preparation() {
    let prepared = Arc::new(AtomicUsize::new(0));
    let plugin = Configured {
        prepared: prepared.clone(),
        applied: Arc::default(),
    };
    let schema =
        ConfigSchema::new(|_: ()| -> Result<u32, ValidationError> { panic!("invalid validator") });
    assert!(matches!(
        schema.prepare(plugin, ()),
        Err(ConfigPrepareError::Validation(ValidationFailure::Panicked))
    ));
    assert_eq!(prepared.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn failed_validation_preserves_the_running_configuration_and_valid_updates_use_native_controls()
 {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let applied = Arc::new(Mutex::new(Vec::new()));
    let plugin = Configured {
        prepared: Arc::default(),
        applied: applied.clone(),
    };
    let schema = schema();
    let handle = runtime
        .context()
        .spawn(schema.prepare(plugin, 7).unwrap())
        .await
        .unwrap();
    let before = handle.state();
    assert!(schema.prepare_update::<Configured>(&handle, -1).is_err());
    assert_eq!(handle.state().config_revision, before.config_revision);
    assert_eq!(handle.state().generation_id, before.generation_id);
    assert_eq!(runtime.context().lookup_service::<Value>().unwrap().0, 7);
    let change = schema.prepare_update::<Configured>(&handle, 9).unwrap();
    handle.update_prepared(change).await.unwrap();
    assert_eq!(handle.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(runtime.context().lookup_service::<Value>().unwrap().0, 9);
    assert_eq!(*applied.lock().unwrap(), [7, 9]);
    handle.dispose().await.unwrap();
    assert!(matches!(
        schema.prepare_update::<Configured>(&handle, 10),
        Err(ConfigPrepareError::Preparation(
            UpdatePreparationError::Closing
        ))
    ));
}

#[test]
fn function_plugins_can_report_structured_issues_without_using_a_schema_adapter() {
    let plugin = FunctionPlugin::new(
        "direct-validation",
        |_: PluginRunContext, _: Arc<u32>| async { Ok::<_, Infallible>(()) },
    )
    .validate(|_| Err::<u32, _>(invalid("not allowed")));
    let error = match PreparedPlugin::prepare(plugin, 1) {
        Err(error) => error,
        Ok(_) => panic!("expected validation failure"),
    };
    let mut source: &(dyn Error + 'static) = &error;
    loop {
        if let Some(error) = source.downcast_ref::<ValidationError>() {
            assert_eq!(error.issues()[0].path, [PathSegment::Field("port".into())]);
            return;
        }
        source = source.source().expect("structured error must be retained");
    }
}

struct LocalConfig;
impl Plugin for LocalConfig {
    type Config = Rc<u32>;
    type Input = u32;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "local-config"
    }
    fn prepare(&self, value: Rc<u32>) -> Result<u32, Infallible> {
        Ok(*value)
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, _: PluginRunContext, _: &u32) -> Result<(), Infallible> {
        Ok(())
    }
}
#[tokio::test]
async fn local_validation_output_can_be_prepared_into_a_sendable_native_input() {
    let schema = ConfigSchema::new(|value: Rc<u32>| Ok(value));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let handle = runtime
        .context()
        .spawn(schema.prepare(LocalConfig, Rc::new(3)).unwrap())
        .await
        .unwrap();
    assert_eq!(handle.state().state, FiberState::Active);
    handle.dispose().await.unwrap();
}
