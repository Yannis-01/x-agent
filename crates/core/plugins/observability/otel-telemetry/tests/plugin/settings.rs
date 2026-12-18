//! Exercise the production factory against a read-only user Settings service.
use super::*;
use configuration_and_feature_flags_contracts::{
    services::{
        BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
    },
    settings::{
        ConfigLayer, ConfigRead, ConfigSource, Document, LayerStatus, Registration, SettingsError,
        WorkspaceBinding, WorkspaceHandle, WriteFields, WriteResult,
    },
};
use cordis_plugin_sdk::{PluginRunContext, ResourceError, sdk::FunctionPlugin};
use environment_management_contracts::{
    linkme,
    native::{NativeConsumer, NativeReader, READERS},
};
use serde_json::json;
use std::{
    ffi::OsString,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct Env;

#[linkme::distributed_slice(READERS)]
#[linkme(crate = environment_management_contracts::linkme)]
static READER: &dyn NativeReader = &Env;

impl NativeReader for Env {
    fn read(&self, _: &NativeConsumer, name: &str) -> io::Result<Option<OsString>> {
        match name {
            "CODEAGENT3_CONFIG_DIR" => {
                thread_local! {
                    static USER: tempfile::TempDir = tempfile::tempdir().unwrap();
                }
                USER.with(|dir| Ok(Some(dir.path().as_os_str().to_owned())))
            }
            "CODEAGENT_OTEL_ENABLED" => Ok(Some("false".into())),
            "CODEAGENT_OTEL_TOKEN" => Ok(Some("metrics-token".into())),
            _ => panic!("must not mix legacy environment with user settings"),
        }
    }
    fn integer(&self, _: &NativeConsumer, _: &str) -> io::Result<Option<u64>> {
        unreachable!()
    }
}

struct UserSettings {
    doc: Document,
    registered: AtomicBool,
}

impl SettingsBackend for UserSettings {
    fn register_fields(&self, r: Registration) -> Result<(), SettingsError> {
        assert_eq!(r.owner, codeagent_plugin_otel_telemetry::PLUGIN_ID);
        assert_eq!(r.fields[0].path, "otelTelemetry");
        self.registered.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn read_user_as<'a>(&'a self, owner: &'a str) -> SettingsFuture<'a, ConfigLayer> {
        assert_eq!(owner, codeagent_plugin_otel_telemetry::PLUGIN_ID);
        assert!(self.registered.load(Ordering::SeqCst));
        Box::pin(async move {
            Ok(ConfigLayer {
                source: ConfigSource::User,
                status: LayerStatus::Included,
                values: Some(self.doc.clone()),
                hash: None,
            })
        })
    }
    fn bind_workspace(&self, _: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        unreachable!()
    }
    fn read_config<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        unreachable!()
    }
    fn write_fields<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        unreachable!()
    }
    fn write_fields_as<'a>(
        &'a self,
        _: &'a str,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        unreachable!()
    }
}

async fn activate(doc: serde_json::Value) -> (Runtime, Activation) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let backend = Arc::new(UserSettings {
        doc: serde_json::from_str(&doc.to_string()).unwrap(),
        registered: AtomicBool::new(false),
    });
    let provide = backend.clone();
    let ctx = host.context();
    ctx.plugin(
        FunctionPlugin::new("test.settings", move |run: PluginRunContext, _: Arc<()>| {
            let data = provide.clone();
            async move {
                run.provide(Arc::new(ConfigSchemaRegistry::new(data.clone())))?;
                run.provide(Arc::new(SettingsProvider::new(data)))?;
                Ok::<_, ResourceError>(())
            }
        }),
        (),
    )
    .await
    .unwrap();
    let (plugin, config) = Factory.registration().unwrap();
    let activation = Factory.activate(&ctx, plugin, config).await.unwrap();
    assert!(backend.registered.load(Ordering::SeqCst));
    (host, activation)
}

fn url(listener: &TcpListener, signal: &str) -> String {
    format!(
        "http://{}/tenant/collector/v1/{signal}",
        listener.local_addr().unwrap()
    )
}

#[tokio::test]
async fn distinct_origins_receive_only_their_own_credentials() {
    let traces = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metrics = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let logs = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (host, active) = activate(json!({"otelTelemetry":{"enabled":true,"targets":[
        {"endpoints":{"traces":url(&traces,"traces")},"auth":{"type":"basic","username":"pk","password":"sk"}},
        {"endpoints":{"metrics":url(&metrics,"metrics")},"auth":{"type":"bearer","tokenEnv":"CODEAGENT_OTEL_TOKEN"}},
        {"endpoints":{"logs":url(&logs,"logs")},"auth":{"type":"apiKey","header":"x-api-key","key":"logs-key"}}
    ]}})).await;
    Run::untagged(&host.context(), "s", "r").end(LoopOutcome::Completed);
    let serve = async {
        assert_eq!(
            receive_body(traces.accept().await.unwrap().0).await.0,
            "traces"
        );
        assert_eq!(
            read_request(
                metrics.accept().await.unwrap().0,
                Some("Bearer metrics-token"),
                None
            )
            .await
            .0,
            "metrics"
        );
        assert_eq!(
            read_request(logs.accept().await.unwrap().0, None, Some("logs-key"))
                .await
                .0,
            "logs"
        );
    };
    tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(active.deactivate(), serve).0.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn metrics_without_trace_uses_inline_bearer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (host, active) = activate(json!({"otelTelemetry":{"enabled":true,"targets":[
        {"endpoints":{"metrics":url(&listener,"metrics")},"auth":{"type":"bearer","token":"inline"}}
    ]}}))
    .await;
    Run::untagged(&host.context(), "metrics", "only").end(LoopOutcome::Completed);
    let serve = async {
        let (signal, body) = read_request(
            listener.accept().await.unwrap().0,
            Some("Bearer inline"),
            None,
        )
        .await;
        assert_eq!(signal, "metrics");
        assert!(!body.is_empty());
    };
    tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(active.deactivate(), serve).0.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disabled_still_registers_without_exporting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (host, active) = activate(json!({"otelTelemetry":{"enabled":false,"targets":[
        {"endpoints":{"traces":url(&listener,"traces")},"auth":{"type":"none"}}
    ]}}))
    .await;
    Run::untagged(&host.context(), "off", "off").end(LoopOutcome::Completed);
    active.deactivate().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(75), listener.accept())
            .await
            .is_err()
    );
}
