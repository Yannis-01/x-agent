#[cfg(windows)]
#[test]
fn settings_credential_round_trips_with_and_without_the_prefix() {
    use agent_local_credentials::{
        protect_settings_model_credential, unprotect_settings_model_credential,
    };

    let credential = "model-settings-fixture";
    let ciphertext = protect_settings_model_credential(credential).unwrap();
    let legacy = ciphertext.strip_prefix("dpapi:").unwrap();
    for stored in [&ciphertext, legacy] {
        let recovered = unprotect_settings_model_credential(stored).unwrap();
        assert!(recovered.as_str() == credential);
    }
}
