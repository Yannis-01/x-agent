use super::*;
use serde_json::{Value, json};

fn value(v: Value) -> SettingsValue {
    serde_json::from_str(&v.to_string()).unwrap()
}

fn block(auth: Value) -> SettingsValue {
    value(json!({"enabled": true, "targets": [
        {"endpoints": {"metrics": "https://example.org/metrics"}, "auth": auth}
    ]}))
}

fn target(auth: Value) -> Result<Target, ConfigError> {
    resolve(&block(auth), |k| match k {
        "CODEAGENT_OTEL_TOKEN" => Ok("test".into()),
        _ => Err(ConfigError),
    })?
    .pop()
    .ok_or(ConfigError)
}

#[test]
fn user_only_and_public_projection_cannot_leak_secrets() {
    let r = registration();
    assert_eq!(r.owner, crate::PLUGIN_ID);
    let field = &r.fields[0];
    for f in std::iter::once(field).chain(&field.properties) {
        assert_eq!(f.writable.as_deref(), Some(&[WritableSource::User][..]));
    }
    let mut d = Document::from([(
        KEY.to_owned(),
        block(json!({"type":"bearer","token":"test"})),
    )]);
    let (_, project) = r.public_projection.unwrap();
    project(&mut d);
    assert_eq!(d[KEY], value(json!({"enabled":true})));
    assert!(crate::env_access::credential("CODEAGENT_OTEL_HEADERS").is_err());
    assert!(crate::env_access::credential("UNRELATED_SECRET").is_err());
}

#[test]
fn typed_authentication_supports_inline_environment_and_file_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, "test\r\n").unwrap();
    for (auth, header, expected) in [
        (
            json!({"type":"basic","username":"pk","password":"sk"}),
            "authorization",
            "Basic cGs6c2s=",
        ),
        (
            json!({"type":"bearer","token":"test"}),
            "authorization",
            "Bearer test",
        ),
        (
            json!({"type":"bearer","tokenEnv":"CODEAGENT_OTEL_TOKEN"}),
            "authorization",
            "Bearer test",
        ),
        (
            json!({"type":"bearer","tokenFile":path}),
            "authorization",
            "Bearer test",
        ),
        (
            json!({"type":"apiKey","header":"X-Key","keyFile":path}),
            "x-key",
            "test",
        ),
    ] {
        let t = target(auth).unwrap();
        assert!(t.traces.is_none() && t.logs.is_none() && t.metrics.is_some());
        assert_eq!(t.headers.len(), 1);
        assert_eq!(t.headers[header], expected);
        assert!(t.headers[header].is_sensitive());
    }
    std::fs::write(&path, r#"{"Authorization":"Bearer test","X-Tenant":"dev"}"#).unwrap();
    let t = target(json!({"type":"headersFile","file":path})).unwrap();
    assert_eq!(t.headers["x-tenant"], "dev");
    assert!(target(json!({"type":"none"})).unwrap().headers.is_empty());
}

#[test]
fn ambiguous_or_missing_auth_cannot_degrade_to_anonymous() {
    for auth in [
        json!({"type":"none","token":"bad"}),
        json!({"type":"bearer","token":"x","tokenEnv":"CODEAGENT_OTEL_TOKEN"}),
        json!({"type":"bearer","tokenFile":"relative"}),
        json!({"type":"bearer","tokenEnv":"MISSING"}),
        json!({"type":"bearer","token":"one\r\nX-Test: two"}),
        json!({"type":"basic","username":"a:b","password":"c"}),
        json!({"type":"basic","username":"a","password":""}),
        json!({"type":"apiKey","header":"hOST","key":"private"}),
        json!({"type":"bearer"}),
        json!({"type":"typo"}),
        json!(null),
    ] {
        assert!(target(auth).is_err());
    }
}

#[test]
fn duplicate_routes_and_cross_origin_reuse_are_rejected() {
    let auth = json!({"type":"none"});
    for endpoints in [
        json!({}),
        json!({"logs":"http://remote.example/logs"}),
        json!({"traces":"https://a/t","logs":"https://b/l"}),
        json!({"traces":"https://a/t","logs":"https://a/t"}),
    ] {
        let config = value(json!({"enabled":true,"targets":[{"auth":auth,"endpoints":endpoints}]}));
        assert!(resolve(&config, |_| panic!()).is_err());
    }
    let config = value(json!({"enabled":true,"targets":[
        {"auth":auth,"endpoints":{"logs":"https://a/logs"}},
        {"auth":auth,"endpoints":{"logs":"https://b/logs"}}
    ]}));
    assert!(resolve(&config, |_| panic!()).is_err());
}

#[test]
fn bad_credentials_and_incomplete_mtls_are_isolated_to_one_receiver() {
    let config = value(json!({"enabled":true,"targets":[
        {"auth":{"type":"bearer","tokenEnv":"MISSING"},"endpoints":{"traces":"https://a/traces"}},
        {"auth":{"type":"none"},"endpoints":{"metrics":"https://b/metrics"},"tls":{"clientCertFile":"cert"}},
        {"auth":{"type":"none"},"endpoints":{"logs":"https://c/logs"}}
    ]}));
    let targets = resolve(&config, |_| Err(ConfigError)).unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].logs.as_ref().unwrap().host_str(), Some("c"));
}
