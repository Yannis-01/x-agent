//! Environment resolution of the Yuanbao credentials.

use crate::plugin::{ENV_SECRET_ID, ENV_SECRET_KEY, ENV_TIMEOUT_MS, resolve};
use std::collections::BTreeMap;

/// A variable source that owns its values.
fn source(values: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let values: BTreeMap<String, String> = values
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    move |name| values.get(name).cloned()
}

#[test]
fn both_secrets_are_required_to_mount() {
    assert!(resolve(source(&[])).unwrap().is_none());
    assert!(resolve(source(&[(ENV_SECRET_ID, "id")])).unwrap().is_none());
    assert!(
        resolve(source(&[(ENV_SECRET_KEY, "key")]))
            .unwrap()
            .is_none()
    );
    let settings = resolve(source(&[
        (ENV_SECRET_ID, " id "),
        (ENV_SECRET_KEY, " key "),
    ]))
    .unwrap()
    .expect("both secrets are present");
    assert_eq!(settings.secret_id, "id");
    assert_eq!(settings.secret_key, "key");
    assert_eq!(settings.timeout, crate::plugin::DEFAULT_TIMEOUT);
}

#[test]
fn an_invalid_timeout_is_reported_by_variable_name() {
    let error = resolve(source(&[
        (ENV_SECRET_ID, "id"),
        (ENV_SECRET_KEY, "key"),
        (ENV_TIMEOUT_MS, "0"),
    ]))
    .err()
    .expect("a zero timeout is rejected");
    assert!(matches!(
        error,
        crate::TencentCloudSearchError::NotPositive { .. }
    ));
}
