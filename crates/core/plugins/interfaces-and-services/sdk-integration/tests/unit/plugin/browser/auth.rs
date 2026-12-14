use super::*;

#[path = "../../../support/browser.rs"]
mod browser_support;

#[test]
fn rotating_manual_issuer_preserves_prior_code_until_its_expiry() {
    use std::time::Duration;

    let origin = "http://127.0.0.1:8765";
    let credentials = codeagent_plugin_identity_and_credentials::create_credentials(
        browser_support::MemoryStore::default(),
    )
    .unwrap();
    credentials
        .register_device(LAUNCHER_DEVICE, "local-user", LAUNCHER_REFERENCE)
        .unwrap();
    let old = credentials
        .issue_token(LAUNCHER_DEVICE, &ISSUER_SCOPES, Duration::from_secs(30))
        .unwrap();
    let old_id = old.token_id.clone();
    let code = credentials
        .issue_browser_nonce(old.expose_secret(), origin, &BROWSER_SCOPES, MAX_TOKEN_TTL)
        .unwrap()
        .unwrap();
    let issuer = LauncherIssuer(Arc::new(Mutex::new(Some(old))));
    let replacement = issuer.issue(&credentials, origin).unwrap().unwrap();
    assert_ne!(
        issuer.0.lock().unwrap().as_ref().unwrap().token_id,
        old_id
    );
    assert_ne!(code.expose_secret(), replacement.expose_secret());
    assert!(
        credentials
            .redeem_browser_nonce(code.expose_secret(), LAUNCHER_DEVICE, origin)
            .unwrap()
            .is_some()
    );
}
