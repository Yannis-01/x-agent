use super::config::*;
use std::{cell::Cell, collections::BTreeMap, env};

#[path = "tests/collector.rs"]
mod collector;

#[test]
fn otlp_gate_requires_live_flags_until_the_shutdown_decision_is_frozen() {
    use configuration_and_feature_flags_contracts::{
        feature_flags::{FeatureAttributes, FeatureEvaluation, FeatureSource},
        services::feature_flags::{FeatureFlagBackend, FeatureFlagSdk},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::watch;

    struct Flags(AtomicBool);
    impl FeatureFlagBackend for Flags {
        fn evaluate(&self, key: &str, _: &FeatureAttributes) -> Option<FeatureEvaluation> {
            assert_eq!(key, super::DISABLE_TRAFFIC);
            Some(FeatureEvaluation::new(
                self.0.load(Ordering::Relaxed).into(),
                FeatureSource::RemoteDefault,
            ))
        }

        fn subscribe(&self) -> watch::Receiver<u64> {
            unreachable!("OTLP only evaluates the current value")
        }
    }

    let gate = super::TrafficGate::new();
    assert!(gate.disabled());
    let flags = Arc::new(Flags(AtomicBool::new(false)));
    assert!(
        gate.flags
            .set(Arc::new(FeatureFlagSdk::new(flags.clone())))
            .is_ok()
    );
    assert!(!gate.disabled());

    flags.0.store(true, Ordering::Relaxed);
    gate.freeze();
    flags.0.store(false, Ordering::Relaxed);
    assert!(gate.disabled());
}

#[test]
fn local_logging_accepts_security_and_plugin_dependency_diagnostics() {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);
    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let captured = Captured::default();
    let writer = captured.clone();
    tracing::subscriber::with_default(super::subscriber(None, move || writer.clone()), || {
        tracing::error!(target: "codeagent_security", severity = "P0", "fixture security event");
        tracing::warn!(
            target: super::LOCAL_WORKER_DEPENDENCY_TARGET,
            missing_optional_services = 1,
            "worker_optional_dependencies_degraded"
        );
        tracing::warn!(
            target: super::LOCAL_WASI_DEPENDENCY_TARGET,
            missing_optional_services = 2,
            "wasi_optional_dependencies_degraded"
        );
        tracing::error!(target: "external_dependency", "fixture external event");
    });
    let lines = captured.0.lock().unwrap();
    let lines: Vec<serde_json::Value> = std::str::from_utf8(&lines)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["target"], "codeagent_security");
    assert_eq!(lines[0]["fields"]["severity"], "P0");
    assert_eq!(lines[1]["target"], super::LOCAL_WORKER_DEPENDENCY_TARGET);
    assert_eq!(lines[1]["fields"]["missing_optional_services"], 1);
    assert_eq!(lines[2]["target"], super::LOCAL_WASI_DEPENDENCY_TARGET);
    assert_eq!(lines[2]["fields"]["missing_optional_services"], 2);
}

fn variables(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, env::VarError> {
    let pairs: BTreeMap<_, _> = pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    move |key| pairs.get(key).cloned().ok_or(env::VarError::NotPresent)
}

#[test]
fn only_codeagent_endpoint_enables_export_transport() {
    let calls = Cell::new(0);
    let transport = |_: Configuration| calls.set(calls.get() + 1);
    let ambient = variables(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4317")]);
    assert_eq!(configure(ambient, transport), Ok(None));
    assert_eq!(calls.get(), 0);
    let explicit = variables(&[(ENDPOINT, "http://127.0.0.1:4317")]);
    assert_eq!(configure(explicit, transport), Ok(Some(())));
    assert_eq!(calls.get(), 1);
}

#[test]
fn rejects_non_tls_remote_targets_and_unsafe_authorities() {
    for endpoint in [
        "",
        "http://example.com:4317",
        "https://user@example.com",
        "https://user@",
        "https://example.com/?q=secret",
        "https://example.com/path",
        "https://:443",
        "https://example.com:",
        "https://example.com:65536",
        "http://127.0.0.1:abc",
    ] {
        assert!(Configuration::read(variables(&[(ENDPOINT, endpoint)])).is_err());
    }
    assert!(Configuration::read(variables(&[(ENDPOINT, "http://[::1]:4317")])).is_ok());
    assert!(
        Configuration::read(variables(&[
            (ENDPOINT, "https://example.com:4317"),
            (SAMPLE_PERCENT, "101")
        ]))
        .is_err()
    );
    assert!(
        Configuration::read(variables(&[
            (ENDPOINT, "http://127.0.0.1:4317"),
            (BEARER, "dummy-test-token")
        ]))
        .is_err()
    );
    let config = Configuration::read(variables(&[
        (ENDPOINT, "https://example.com:4317"),
        (SAMPLE_PERCENT, "25"),
        (BEARER, "dummy-test-token"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(config.sampling_ratio, 0.25);
    assert!(config.authorization.unwrap().is_sensitive());
}
