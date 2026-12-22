use super::*;

const ENDPOINT: &str = "https://collector.example.org/prefix/v1/traces";

fn config(endpoint: &str, extra: &[(&str, &str)]) -> Result<Target, ConfigError> {
    let config = Config::from_lookup(|key| {
        match key {
            "CODEAGENT_OTEL_ENABLED" => Some("true"),
            "CODEAGENT_OTEL_TRACES_ENDPOINT" => Some(endpoint),
            _ => extra.iter().find(|(k, _)| *k == key).map(|(_, v)| *v),
        }
        .map(str::to_owned)
    })?
    .ok_or(ConfigError)?;
    let Source::Explicit(target) = config.source else {
        panic!()
    };
    Ok(*target)
}

#[test]
fn environment_declaration_is_read_only_and_scoped_to_telemetry() {
    use environment_management_contracts::{Scope, native::CONSUMERS};
    let declaration = CONSUMERS
        .iter()
        .find(|entry| entry.matches(&env_access::ENVIRONMENT))
        .unwrap();
    assert_eq!(declaration.owner(), crate::PLUGIN_ID);
    let fields = declaration.fields();
    assert_eq!(fields.len(), 15);
    for (name, sensitive) in [
        ("CODEAGENT3_CONFIG_DIR", false),
        ("CODEAGENT_OTEL_ENABLED", false),
        ("CODEAGENT_OTEL_TRACES_ENDPOINT", false),
        ("CODEAGENT_OTEL_METRICS_ENDPOINT", false),
        ("CODEAGENT_OTEL_LOGS_ENDPOINT", false),
        ("CODEAGENT_OTEL_ALLOW_INSECURE_HTTP", false),
        ("CODEAGENT_OTEL_CA_FILE", false),
        ("CODEAGENT_OTEL_HEADERS", true),
        ("CODEAGENT_OTEL_HEADERS_FILE", true),
        ("CODEAGENT_OTEL_TOKEN", true),
        ("CODEAGENT_OTEL_PASSWORD", true),
        ("CODEAGENT_OTEL_API_KEY", true),
        ("CODEAGENT_OTEL_TRACES_SECRET", true),
        ("CODEAGENT_OTEL_METRICS_SECRET", true),
        ("CODEAGENT_OTEL_LOGS_SECRET", true),
    ] {
        let field = fields.iter().find(|field| field.name == name).unwrap();
        assert_eq!(field.sensitive, sensitive);
        for scope in [Scope::Temporary, Scope::User, Scope::System] {
            assert!(!field.can_write(scope));
        }
    }
    assert!(!env_access::ENVIRONMENT.declared("CODEAGENT_OTLP_ENDPOINT"));
}

#[test]
fn signal_endpoints_are_opt_in_and_share_one_credential_origin() {
    let c = config(ENDPOINT, &[]).unwrap();
    assert!(c.metrics.is_none() && c.logs.is_none());
    let metrics = "https://collector.example.org/v1/metrics";
    let logs = "https://collector.example.org/v1/logs";
    assert!(
        config(
            ENDPOINT,
            &[(env_access::METRICS, metrics), (env_access::LOGS, logs)]
        )
        .is_ok()
    );
    for other in [
        ENDPOINT,
        "https://other.example.org/v1/logs",
        "https://collector.example.org:8443/v1/logs",
        metrics,
    ] {
        assert!(
            config(
                ENDPOINT,
                &[(env_access::METRICS, metrics), (env_access::LOGS, other)]
            )
            .is_err()
        );
    }
}

#[test]
fn a_failed_environment_read_rejects_the_exporter_instead_of_omitting_credentials() {
    for failed in [
        env_access::HEADERS,
        env_access::HEADERS_FILE,
        env_access::CA_FILE,
    ] {
        let result = Config::try_from_lookup(|name| match name {
            env_access::ENABLED => Ok(Some("true".into())),
            env_access::ENDPOINT => Ok(Some(ENDPOINT.into())),
            key if key == failed => Err(ConfigError),
            _ => Ok(None),
        });
        assert!(result.is_err());
    }
}

#[test]
fn disabled_by_default_and_requires_an_explicit_endpoint() {
    for value in [None, Some("0"), Some("false")] {
        let disabled = Config::from_lookup(|key| {
            assert_eq!(key, "CODEAGENT_OTEL_ENABLED");
            value.map(str::to_owned)
        });
        assert!(disabled.unwrap().is_none());
    }
    for value in ["enabled?", "1"] {
        assert!(
            Config::from_lookup(|key| match key {
                "CODEAGENT_OTEL_ENABLED" => Some(value.into()),
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT" => Some(ENDPOINT.into()),
                _ => None,
            })
            .is_err()
        );
    }
}

#[test]
fn preserves_the_full_destination_without_adding_a_path_or_credentials() {
    for endpoint in [
        ENDPOINT,
        "https://collector.example.org:8443/custom%20path/",
    ] {
        let c = config(endpoint, &[]).unwrap();
        assert_eq!(c.traces.unwrap().as_str(), endpoint);
        assert!(c.headers.is_empty());
    }
    for endpoint in [
        "https://collector",
        "https://collector/",
        "https:///collector/traces",
        "https:collector/prefix://another/traces",
        "https://@collector/traces",
        "https://user:password@collector/traces",
        "https://user@collector/traces",
        "https://collector/traces?token=secret",
        "https://collector/traces#anchor",
        "https://collector/tra\nces",
        "https://collector\\traces",
        "ftp://localhost/traces",
        "/v1/traces",
    ] {
        assert!(config(endpoint, &[]).is_err(), "{endpoint}");
    }
}

#[test]
fn cleartext_requires_loopback_or_explicit_consent() {
    for endpoint in [
        "http://127.0.0.1:4318/v1/traces",
        "http://[::1]:4318/v1/traces",
        "http://localhost/traces",
    ] {
        assert!(config(endpoint, &[]).is_ok());
        assert!(config(endpoint, &[("CODEAGENT_OTEL_CA_FILE", "/ca.pem")]).is_err());
    }
    let key = "CODEAGENT_OTEL_ALLOW_INSECURE_HTTP";
    for endpoint in [
        "http://collector/traces",
        "http://localhost.example.org/traces",
    ] {
        assert!(config(endpoint, &[]).is_err());
        assert!(config(endpoint, &[(key, "false")]).is_err());
        assert!(config(endpoint, &[(key, "yes")]).is_err());
        assert!(config(endpoint, &[(key, "1")]).is_ok());
    }
    assert!(config("ftp://collector/traces", &[(key, "true")]).is_err());
}

#[test]
fn accepts_independent_authentication_and_tenant_headers_as_sensitive_values() {
    for auth in ["Basic dGVzdDp0ZXN0", "Bearer test-secret"] {
        let json = format!(r#"{{"Authorization":"{auth}","x-tenant-id":"private-tenant"}}"#);
        let headers = config(ENDPOINT, &[("CODEAGENT_OTEL_HEADERS", &json)])
            .unwrap()
            .headers;
        assert_eq!(headers.len(), 2);
        assert_eq!(headers["authorization"], auth);
        assert_eq!(headers["X-Tenant-Id"], "private-tenant");
        assert!(headers.values().all(HeaderValue::is_sensitive));
    }
}

#[test]
fn rejects_ambiguous_malformed_and_transport_headers() {
    for json in [
        "",
        "[]",
        "null",
        "{} {}",
        r#"{"key":true}"#,
        r#"{"key":123}"#,
        r#"{"key":["value"]}"#,
        r#"{"key":null}"#,
        r#"{"bad key":"value"}"#,
        r#"{"X-Token":"value\r\nHost: unexpected"}"#,
        r#"{"X-Token":"one","X-Token":"two"}"#,
        r#"{"X-Token":"one","x-token":"two"}"#,
        r#"{"X-Token":"one","X-\u0054oken":"two"}"#,
    ] {
        assert!(
            config(ENDPOINT, &[("CODEAGENT_OTEL_HEADERS", json)]).is_err(),
            "{json}"
        );
    }
    for name in [
        "HOST",
        "cOnTent-Length",
        "Content-Type",
        "Content-Encoding",
        "Transfer-Encoding",
        "Accept-Encoding",
        "TE",
        "Trailer",
        "Connection",
        "Proxy-Connection",
        "Proxy-Authorization",
        "Proxy-Authenticate",
        "Upgrade",
        "HTTP2-Settings",
        "Expect",
        "Keep-Alive",
    ] {
        let json = format!(r#"{{"{name}":"value"}}"#);
        assert!(
            config(ENDPOINT, &[("CODEAGENT_OTEL_HEADERS", &json)]).is_err(),
            "{name}"
        );
    }
}

#[test]
fn enforces_header_count_and_encoded_size_limits() {
    let mut headers = serde_json::Map::new();
    for n in 0..=32 {
        headers.insert(format!("x-id-{n}"), "value".into());
        let json = serde_json::to_string(&headers).unwrap();
        assert_eq!(
            config(ENDPOINT, &[("CODEAGENT_OTEL_HEADERS", &json)]).is_ok(),
            n < 32
        );
    }
    let json = format!("{:16384}", "{}");
    assert!(config(ENDPOINT, &[("CODEAGENT_OTEL_HEADERS", &json)]).is_ok());
    assert!(config(ENDPOINT, &[("CODEAGENT_OTEL_HEADERS", &(json + " "))]).is_err());
}

#[test]
fn header_file_is_absolute_bounded_and_exclusive_with_inline_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("headers.json");
    let file = ("CODEAGENT_OTEL_HEADERS_FILE", path.to_str().unwrap());
    assert!(config(ENDPOINT, &[file]).is_err());
    assert!(config(ENDPOINT, &[(file.0, "relative/headers.json")]).is_err());
    assert!(config(ENDPOINT, &[(file.0, dir.path().to_str().unwrap())]).is_err());

    std::fs::write(&path, b"{\"x-api-key\":\"private\"}\r\n").unwrap();
    let headers = config(ENDPOINT, &[file]).unwrap().headers;
    assert_eq!(headers["x-api-key"], "private");
    assert!(headers["x-api-key"].is_sensitive());
    assert!(config(ENDPOINT, &[file, ("CODEAGENT_OTEL_HEADERS", "{}")]).is_err());
    std::fs::write(&path, r#"{"Host":"invalid"}"#).unwrap();
    assert!(config(ENDPOINT, &[file]).is_err());
    std::fs::write(&path, format!("{:16384}", "{}")).unwrap();
    assert!(config(ENDPOINT, &[file]).is_ok());
    std::fs::write(&path, format!("{:16385}", "{}")).unwrap();
    assert!(config(ENDPOINT, &[file]).is_err());
}

#[test]
fn errors_never_echo_credentials_or_endpoints() {
    let error = config(
        ENDPOINT,
        &[(
            "CODEAGENT_OTEL_HEADERS",
            r#"{"Authorization":"secret","Host":"forbidden"}"#,
        )],
    )
    .err()
    .unwrap();
    let message = format!("{error:?} {error}");
    assert!(!message.contains("secret"));
    assert!(!message.contains(ENDPOINT));
}
