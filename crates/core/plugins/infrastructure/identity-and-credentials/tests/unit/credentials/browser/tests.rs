use super::*;

#[test]
fn nonce_rejects_exact_expiry_before_issuance_and_respects_earlier_launcher_expiry() {
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    assert!(
        store
            .register_device_identity("d", "owner", "keychain:d", 10)
            .unwrap()
    );
    let credentials = CredentialManager::new(store).unwrap();
    let issuer = credentials
        .issue_at(
            "d",
            &[TokenScope::Bootstrap, TokenScope::Read],
            Duration::from_secs(300),
            20,
        )
        .unwrap();
    let origin = "http://[::1]:8765";
    let nonce = credentials
        .issue_browser_nonce_at(
            issuer.expose_secret(),
            origin,
            &[TokenScope::Read],
            Duration::from_secs(300),
            30,
        )
        .unwrap()
        .unwrap();
    assert_eq!(nonce.expires_at, 90);
    for now in [29, 90, 91] {
        assert!(
            credentials
                .redeem_browser_nonce_at(nonce.expose_secret(), "d", origin, now)
                .unwrap()
                .is_none()
        );
    }
    let near_expiry = credentials
        .issue_browser_nonce_at(
            issuer.expose_secret(),
            origin,
            &[TokenScope::Read],
            Duration::from_secs(300),
            305,
        )
        .unwrap()
        .unwrap();
    assert_eq!(near_expiry.expires_at, 320);
    let token = credentials
        .redeem_browser_nonce_at(near_expiry.expose_secret(), "d", origin, 319)
        .unwrap()
        .unwrap();
    assert_eq!(token.expires_at, 320);
}

#[test]
fn csrf_hmac_matches_rfc_and_proof_is_bound_to_token_and_service_instance() {
    // RFC 4231 case 1，短密钥扩展时衬零不改变 HMAC。
    let mut key = [0_u8; 32];
    key[..20].fill(0x0b);
    assert_eq!(
        hex::encode(hmac_sha256(&key, &[], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    let credentials = CredentialManager::new(store.clone()).unwrap();
    let bearer = "1".repeat(64);
    let another = "2".repeat(64);
    let proof = credentials.browser_csrf_proof(&bearer);
    assert!(credentials.clone().verify_browser_csrf(&bearer, &proof));
    assert!(!credentials.verify_browser_csrf(&another, &proof));
    assert!(!credentials.verify_browser_csrf(&bearer, "short"));
    assert!(
        !credentials.verify_browser_csrf("invalid", &credentials.browser_csrf_proof("invalid"))
    );
    let replacement = CredentialManager::new(store).unwrap();
    assert!(!replacement.verify_browser_csrf(&bearer, &proof));
}

#[test]
fn monotonic_deadline_prevents_a_backward_clock_change_from_extending_nonce() {
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    assert!(
        store
            .register_device_identity("d", "owner", "keychain:d", 10)
            .unwrap()
    );
    let credentials = CredentialManager::new(store).unwrap();
    let ttl = Duration::from_secs(300);
    let launcher = credentials
        .issue_at("d", &[TokenScope::Bootstrap, TokenScope::Read], ttl, 10)
        .unwrap();
    let origin = "http://127.0.0.1";
    let nonce = credentials
        .issue_browser_nonce_at(
            launcher.expose_secret(),
            origin,
            &[TokenScope::Read],
            ttl,
            20,
        )
        .unwrap()
        .unwrap();
    credentials
        .browser
        .pending()
        .unwrap()
        .get_mut(&nonce_digest(nonce.expose_secret()))
        .unwrap()
        .deadline = Instant::now();
    assert!(
        credentials
            .redeem_browser_nonce_at(nonce.expose_secret(), "d", origin, 25)
            .unwrap()
            .is_none()
    );
}
