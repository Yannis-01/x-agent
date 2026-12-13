use super::*;
use std::collections::BTreeMap;

fn variables(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, env::VarError> {
    let pairs: BTreeMap<_, _> = pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    move |key| pairs.get(key).cloned().ok_or(env::VarError::NotPresent)
}

#[test]
fn only_codeagent_endpoint_enables_export_transport() {
    let ambient = variables(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4317")]);
    assert!(OtlpConfiguration::read(ambient).unwrap().is_none());
    let explicit = variables(&[(ENDPOINT, "http://127.0.0.1:4317")]);
    let config = OtlpConfiguration::read(explicit).unwrap().unwrap();
    let (endpoint, sampling_ratio, authorization) = config.into_parts();
    assert_eq!(endpoint, "http://127.0.0.1:4317");
    assert_eq!(sampling_ratio, 1.0);
    assert!(authorization.is_none());
}

#[test]
fn missing_or_invalid_endpoint_never_loads_the_token() {
    for endpoint in [None, Some("http://example.com")] {
        let result = OtlpConfiguration::read(|key| {
            assert_eq!(key, ENDPOINT);
            endpoint.map(str::to_owned).ok_or(env::VarError::NotPresent)
        });
        assert!(matches!(
            (endpoint, result),
            (None, Ok(None)) | (Some(_), Err(_))
        ));
    }
}

#[test]
fn malformed_token_cannot_be_sent_as_metadata() {
    let long_token = "x".repeat(4097);
    for token in [
        "",
        "invalid token",
        "non-ascii-值",
        "value\n",
        long_token.as_str(),
    ] {
        assert!(
            OtlpConfiguration::read(variables(&[
                (ENDPOINT, "https://example.com:4317"),
                (BEARER, token),
            ]))
            .is_err()
        );
    }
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
        assert!(OtlpConfiguration::read(variables(&[(ENDPOINT, endpoint)])).is_err());
    }
    assert!(OtlpConfiguration::read(variables(&[(ENDPOINT, "http://[::1]:4317")])).is_ok());
    assert!(
        OtlpConfiguration::read(variables(&[
            (ENDPOINT, "https://example.com:4317"),
            (SAMPLE_PERCENT, "101")
        ]))
        .is_err()
    );
    assert!(
        OtlpConfiguration::read(variables(&[
            (ENDPOINT, "http://127.0.0.1:4317"),
            (BEARER, "dummy-test-token")
        ]))
        .is_err()
    );
    let config = OtlpConfiguration::read(variables(&[
        (ENDPOINT, "https://example.com:4317"),
        (SAMPLE_PERCENT, "25"),
        (BEARER, "dummy-test-token"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(config.sampling_ratio, 0.25);
    assert!(config.authorization.unwrap().is_sensitive());
}
