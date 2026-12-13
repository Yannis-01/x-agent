//! 使用真实 Cordis 调用方，整个测试只写入内存中的临时变量。
#[path = "support/catalog.rs"]
mod support;
use codeagent_plugin_environment_management::{
    EnvironmentConfig, EnvironmentManagementPlugin, Factory,
};
use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, InjectSpec, Plugin, PluginRunContext, Runtime,
};
use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, EnvironmentWriter, Field, Scope,
};
use std::{
    convert::Infallible,
    ffi::OsStr,
    io,
    sync::{Arc, Mutex},
};
use support::catalog;

struct Consumer {
    name: &'static str,
    startup_field: Option<Field>,
}

impl Plugin for Consumer {
    type Config = Arc<Mutex<Option<PluginRunContext>>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        self.name
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<EnvironmentRegistry>()
            .require::<EnvironmentProvider>()
            .require::<EnvironmentWriter>()
    }

    async fn apply(&self, caller: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        if let Some(field) = &self.startup_field {
            caller
                .get::<EnvironmentRegistry>()
                .map_err(io::Error::other)?
                .call(|service, _| service.register_fields(&caller, std::slice::from_ref(field)))
                .map_err(io::Error::other)??;
        }
        *input.lock().unwrap() = Some(caller);
        Ok(())
    }
}

async fn consumer(context: &Context) -> (FiberHandle, PluginRunContext) {
    named_consumer(context, "test.environment.consumer").await
}

async fn named_consumer(context: &Context, name: &'static str) -> (FiberHandle, PluginRunContext) {
    let slot = Arc::new(Mutex::new(None));
    let handle = context
        .plugin(
            Consumer {
                name,
                startup_field: None,
            },
            slot.clone(),
        )
        .await
        .unwrap();
    assert_eq!(handle.state().state, FiberState::Active);
    let caller = slot.lock().unwrap().take().unwrap();
    (handle, caller)
}

#[tokio::test]
async fn isolated_config_is_ready_without_activating_process_declarations() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let activation = Factory
        .activate(
            &context,
            EnvironmentManagementPlugin,
            EnvironmentConfig::isolated(),
        )
        .await
        .unwrap();
    EnvironmentManagementPlugin::ensure_ready(&context)
        .await
        .unwrap();
    assert!(catalog(&context).is_empty());
    let (handle, caller) = consumer(&context).await;
    caller
        .get::<EnvironmentRegistry>()
        .unwrap()
        .call(|registry, _| registry.register_fields(&caller, &[Field::new("PATH")]))
        .unwrap()
        .unwrap();
    let provider = caller.get::<EnvironmentProvider>().unwrap();
    let read = |scope| {
        provider
            .call(|service, _| service.read(&caller, scope, "PATH"))
            .unwrap()
    };
    assert!(read(Scope::Temporary).unwrap().is_none());
    for scope in [Scope::User, Scope::System] {
        assert_eq!(read(scope).unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
    handle.dispose().await.unwrap();
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn registration_is_scoped_to_one_consumer_and_dropped_on_unload() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let environment = EnvironmentConfig::isolated();
    let activation = Factory
        .activate(&context, EnvironmentManagementPlugin, environment)
        .await
        .unwrap();
    let (first, a) = consumer(&context).await;
    let (second, b) = consumer(&context).await;
    let registry = a.get::<EnvironmentRegistry>().unwrap();
    let writer = a.get::<EnvironmentWriter>().unwrap();
    let read = |caller: &PluginRunContext| {
        caller
            .get::<EnvironmentProvider>()
            .unwrap()
            .call(|service, _| service.read(caller, Scope::Temporary, "APP_MODE"))
            .unwrap()
            .unwrap()
    };
    let value = Some(OsStr::new("dev"));
    let write = |scope| {
        writer
            .call(|service, _| service.write(&a, scope, "APP_MODE", value))
            .unwrap()
    };
    assert_eq!(
        write(Scope::Temporary).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    registry
        .call(|service, _| {
            service.register_fields(&a, &[Field::new("APP_MODE").writable(Scope::Temporary)])
        })
        .unwrap()
        .unwrap();
    let declarations = registry
        .call(|service, _| service.catalog())
        .unwrap()
        .unwrap();
    assert_eq!(declarations.len(), 1);
    assert_eq!(declarations[0].file, file!());
    assert!(declarations[0].owner.contains("test.environment.consumer"));
    assert_eq!(
        write(Scope::User).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    write(Scope::Temporary).unwrap();
    assert_eq!(read(&a).as_deref(), value);
    assert_eq!(read(&b), None);

    b.get::<EnvironmentRegistry>()
        .unwrap()
        .call(|service, _| service.register_fields(&b, &[Field::new("APP_MODE")]))
        .unwrap()
        .unwrap();
    assert_eq!(read(&b).as_deref(), value);
    let denied = b
        .get::<EnvironmentWriter>()
        .unwrap()
        .call(|service, _| service.write(&b, Scope::Temporary, "APP_MODE", None))
        .unwrap()
        .unwrap_err();
    assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
    first.dispose().await.unwrap();
    assert_eq!(catalog(&context).len(), 1);
    assert_eq!(read(&b).as_deref(), value);
    second.dispose().await.unwrap();
    assert!(catalog(&context).is_empty());
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn retiring_a_provider_revokes_its_services_and_preserves_other_registrations() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let environment = EnvironmentConfig::isolated();
    let other_runtime = Runtime::new(tokio::runtime::Handle::current());
    let other_context = other_runtime.context();
    let other_host = Factory
        .activate(
            &other_context,
            EnvironmentManagementPlugin,
            environment.clone(),
        )
        .await
        .unwrap();
    let (other_handle, other) = consumer(&other_context).await;
    other
        .get::<EnvironmentRegistry>()
        .unwrap()
        .call(|registry, _| registry.register_fields(&other, &[Field::new("OTHER")]))
        .unwrap()
        .unwrap();
    let activation = Factory
        .activate(&context, EnvironmentManagementPlugin, environment)
        .await
        .unwrap();
    let (handle, caller) = consumer(&context).await;
    let registry = caller
        .get::<EnvironmentRegistry>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let provider = caller
        .get::<EnvironmentProvider>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let writer = caller
        .get::<EnvironmentWriter>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    registry
        .register_fields(&caller, &[Field::new("LATE")])
        .unwrap();
    assert_eq!(registry.catalog().unwrap().len(), 2);
    activation.deactivate().await.unwrap();
    assert!(context.get::<EnvironmentRegistry>().is_err());
    assert!(context.get::<EnvironmentProvider>().is_err());
    assert!(context.get::<EnvironmentWriter>().is_err());
    assert!(registry.catalog().is_err());
    assert!(
        registry
            .register_fields(&caller, &[Field::new("NEW")])
            .is_err()
    );
    assert!(provider.read(&caller, Scope::Temporary, "LATE").is_err());
    assert!(
        writer
            .write(&caller, Scope::Temporary, "LATE", None)
            .is_err()
    );
    let remaining = catalog(&other_context);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].field.name, "OTHER");
    handle.dispose().await.unwrap();
    other_handle.dispose().await.unwrap();
    other_host.deactivate().await.unwrap();
}

#[tokio::test]
async fn a_restarted_consumer_registers_during_apply_and_its_previous_grants_expire() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let environment = EnvironmentConfig::isolated();
    let activation = Factory
        .activate(&context, EnvironmentManagementPlugin, environment)
        .await
        .unwrap();
    let slot = Arc::new(Mutex::new(None));
    let plugin = Consumer {
        name: "test.environment.startup",
        startup_field: Some(Field::new("EARLY")),
    };
    let handle = context.plugin(plugin, slot.clone()).await.unwrap();
    let previous = slot.lock().unwrap().take().unwrap();
    previous
        .get::<EnvironmentRegistry>()
        .unwrap()
        .call(|service, _| service.register_fields(&previous, &[Field::new("LATE")]))
        .unwrap()
        .unwrap();
    assert_eq!(catalog(&context).len(), 2);
    assert_eq!(handle.restart().await.unwrap().state, FiberState::Active);
    let current = slot.lock().unwrap().take().unwrap();
    let declarations = catalog(&context);
    assert_eq!(declarations.len(), 1);
    assert_eq!(declarations[0].field.name, "EARLY");
    assert!(
        current
            .get::<EnvironmentRegistry>()
            .unwrap()
            .call(|service, _| service.register_fields(&previous, &[Field::new("STALE")]))
            .unwrap()
            .is_err()
    );
    handle.dispose().await.unwrap();
    assert!(catalog(&context).is_empty());
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn concurrent_retries_are_idempotent_and_conflicts_reject_the_whole_batch() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let environment = EnvironmentConfig::isolated();
    let activation = Factory
        .activate(&context, EnvironmentManagementPlugin, environment)
        .await
        .unwrap();
    let (handle, caller) = consumer(&context).await;
    let registry = caller.get::<EnvironmentRegistry>().unwrap();
    let register = |fields: &[Field]| {
        registry
            .call(|service, _| service.register_fields(&caller, fields))
            .unwrap()
    };
    let readonly = Field::new("MODE");
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|threads| {
        for _ in 0..4 {
            threads.spawn(|| {
                barrier.wait();
                register(&[readonly.clone(), readonly.clone()]).unwrap();
            });
        }
    });
    assert_eq!(catalog(&context).len(), 1);
    let conflict =
        Field::new(if cfg!(windows) { "mode" } else { "MODE" }).writable(Scope::Temporary);
    let error = register(&[Field::new("EXTRA"), conflict]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(register(&[Field::new("EXTRA"), Field::new("EXTRA").sensitive()]).is_err());
    let declarations = catalog(&context);
    assert_eq!(declarations.len(), 1);
    assert!(!declarations[0].field.can_write(Scope::Temporary));
    register(&[readonly, Field::new("EXTRA")]).unwrap();
    assert_eq!(catalog(&context).len(), 2);
    handle.dispose().await.unwrap();
    assert!(catalog(&context).is_empty());
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn same_named_consumers_in_two_runtimes_cannot_borrow_each_others_grants() {
    let runtime_a = Runtime::new(tokio::runtime::Handle::current());
    let runtime_b = Runtime::new(tokio::runtime::Handle::current());
    let environment = EnvironmentConfig::isolated();
    let host_a = Factory
        .activate(
            &runtime_a.context(),
            EnvironmentManagementPlugin,
            environment.clone(),
        )
        .await
        .unwrap();
    let host_b = Factory
        .activate(
            &runtime_b.context(),
            EnvironmentManagementPlugin,
            environment,
        )
        .await
        .unwrap();
    let (handle_a, a) = consumer(&runtime_a.context()).await;
    let (handle_b, b) = consumer(&runtime_b.context()).await;
    let registry_a = a.get::<EnvironmentRegistry>().unwrap();
    registry_a
        .call(|service, _| {
            service.register_fields(&a, &[Field::new("MODE").writable(Scope::Temporary)])
        })
        .unwrap()
        .unwrap();
    a.get::<EnvironmentWriter>()
        .unwrap()
        .call(|service, _| service.write(&a, Scope::Temporary, "MODE", Some(OsStr::new("dev"))))
        .unwrap()
        .unwrap();
    let reader_b = b.get::<EnvironmentProvider>().unwrap();
    let read = |caller| {
        reader_b
            .call(|service, _| service.read(caller, Scope::Temporary, "MODE"))
            .unwrap()
    };
    assert!(read(&b).unwrap().is_none());
    assert_eq!(
        read(&a).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        registry_a
            .call(|service, _| service.register_fields(&b, &[Field::new("MODE")]))
            .unwrap()
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    b.get::<EnvironmentRegistry>()
        .unwrap()
        .call(|service, _| service.register_fields(&b, &[Field::new("MODE")]))
        .unwrap()
        .unwrap();
    handle_a.dispose().await.unwrap();
    host_a.deactivate().await.unwrap();
    assert_eq!(read(&b).unwrap().as_deref(), Some(OsStr::new("dev")));
    assert_eq!(catalog(&runtime_b.context()).len(), 1);
    handle_b.dispose().await.unwrap();
    host_b.deactivate().await.unwrap();
}

mod model {
    use super::Field;
    environment_management_contracts::declare!(
        "model_custom",
        Field::new("TEST_FIXED_MODEL_KEY").sensitive()
    );
}

#[tokio::test]
async fn model_credentials_use_one_read_only_grant_per_request() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let environment = EnvironmentManagementPlugin::process_config();
    let activation = Factory
        .activate(&context, EnvironmentManagementPlugin, environment)
        .await
        .unwrap();
    EnvironmentManagementPlugin::ensure_ready(&context)
        .await
        .unwrap();
    let (other, untrusted) = named_consumer(&context, "codeagent.env.model_custom").await;
    let denied = untrusted
        .get::<EnvironmentProvider>()
        .unwrap()
        .call(|service, _| service.read_credential(&untrusted, "PATH"))
        .unwrap()
        .unwrap_err();
    assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
    let reader = &model::ENVIRONMENT;
    for invalid in ["", "API_*", "KEY=value", "KEY\0"] {
        assert_eq!(
            reader.credential(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(reader.read("PATH").unwrap().is_none());
    assert!(
        reader
            .credential("ENV_TEST_UNKNOWN_X860")
            .unwrap()
            .is_none()
    );
    assert_eq!(reader.credential("PATH").unwrap(), std::env::var_os("PATH"));
    assert!(reader.read("PATH").unwrap().is_none());
    assert_eq!(catalog(&context).len(), 1);
    other.dispose().await.unwrap();
    activation.deactivate().await.unwrap();
    assert!(reader.credential("PATH").is_err());
    assert!(context.get::<EnvironmentRegistry>().is_err());
}
