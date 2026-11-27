//! 本机浏览器引导的权限、绑定、撤销和并发回归。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::device_credentials::{DeviceCredentials, TokenScope};
use std::{sync::Barrier, thread, time::Duration};

const ORIGIN: &str = "http://127.0.0.1:8765";
const TTL: Duration = Duration::from_secs(300);

fn credentials() -> (SqliteStore, DeviceCredentials) {
    let store = SqliteStore::open_in_memory().unwrap();
    let credentials =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    credentials
        .register_device("desktop-1", "owner-1", "keychain:desktop")
        .unwrap();
    (store, credentials)
}

#[test]
fn browser_nonce_requires_the_exact_device_and_origin_and_mints_once() {
    let (_, credentials) = credentials();
    let issuer = credentials
        .issue_token("desktop-1", &[TokenScope::Bootstrap, TokenScope::Read], TTL)
        .unwrap();
    let nonce = credentials
        .issue_browser_nonce(issuer.expose_secret(), ORIGIN, &[TokenScope::Read], TTL)
        .unwrap()
        .unwrap();
    let secret = nonce.expose_secret();
    assert_eq!(nonce.device_id, "desktop-1");
    assert!(!format!("{nonce:?}").contains(secret));
    assert!(
        credentials
            .redeem_browser_nonce(secret, "desktop-1", "http://127.0.0.1:8766")
            .unwrap()
            .is_none()
    );
    assert!(
        credentials
            .redeem_browser_nonce(secret, "other-device", ORIGIN)
            .unwrap()
            .is_none()
    );
    let token = credentials
        .redeem_browser_nonce(secret, "desktop-1", ORIGIN)
        .unwrap()
        .unwrap();
    let authenticated = credentials
        .authenticate(token.expose_secret(), TokenScope::Read)
        .unwrap()
        .unwrap();
    assert_eq!(authenticated.device_id, "desktop-1");
    assert_eq!(authenticated.owner_id, "owner-1");
    assert_eq!(authenticated.scopes, [TokenScope::Read]);
    assert!(token.expires_at <= issuer.expires_at);
    assert!(
        credentials
            .redeem_browser_nonce(secret, "desktop-1", ORIGIN)
            .unwrap()
            .is_none()
    );
}

#[test]
fn caller_cannot_use_or_delegate_scopes_beyond_the_launcher_grant() {
    let (_, credentials) = credentials();
    let browser = credentials
        .issue_token("desktop-1", &[TokenScope::Read, TokenScope::Write], TTL)
        .unwrap();
    let launcher = credentials
        .issue_token("desktop-1", &[TokenScope::Read, TokenScope::Bootstrap], TTL)
        .unwrap();
    for secret in ["missing", browser.expose_secret()] {
        assert!(
            credentials
                .issue_browser_nonce(secret, ORIGIN, &[TokenScope::Read], TTL)
                .unwrap()
                .is_none()
        );
    }
    assert!(
        credentials
            .issue_browser_nonce(launcher.expose_secret(), ORIGIN, &[TokenScope::Write], TTL)
            .unwrap()
            .is_none()
    );
    assert!(
        credentials
            .issue_browser_nonce(
                launcher.expose_secret(),
                ORIGIN,
                &[TokenScope::Bootstrap],
                TTL
            )
            .is_err()
    );
    for origin in [
        "http://localhost:8765",
        "http://127.0.0.1:8765/path",
        "http://127.0.0.1:80",
        "http://127.0.0.1:0",
        "http://example.invalid",
        "https://127.0.0.1:8765",
        "null",
    ] {
        assert!(
            credentials
                .issue_browser_nonce(launcher.expose_secret(), origin, &[TokenScope::Read], TTL)
                .is_err()
        );
    }
}

#[test]
fn concurrent_redemption_can_succeed_only_once_and_new_epoch_cannot_redeem() {
    let (store, credentials) = credentials();
    let launcher = credentials
        .issue_token("desktop-1", &[TokenScope::Read, TokenScope::Bootstrap], TTL)
        .unwrap();
    let nonce = credentials
        .issue_browser_nonce(launcher.expose_secret(), ORIGIN, &[TokenScope::Read], TTL)
        .unwrap()
        .unwrap();
    let replacement = codeagent_plugin_identity_and_credentials::create_credentials(store).unwrap();
    assert!(
        replacement
            .redeem_browser_nonce(nonce.expose_secret(), "desktop-1", ORIGIN)
            .unwrap()
            .is_none()
    );

    let barrier = Barrier::new(8);
    let secret = nonce.expose_secret();
    thread::scope(|scope| {
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let clone = credentials.clone();
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    clone
                        .redeem_browser_nonce(secret, "desktop-1", ORIGIN)
                        .unwrap()
                        .is_some()
                })
            })
            .collect();
        assert_eq!(
            tasks
                .into_iter()
                .map(|task| u32::from(task.join().unwrap()))
                .sum::<u32>(),
            1
        );
    });
}

#[test]
fn revoking_the_launchers_token_invalidates_its_unredeemed_nonce() {
    let (_, credentials) = credentials();
    let launcher = credentials
        .issue_token("desktop-1", &[TokenScope::Read, TokenScope::Bootstrap], TTL)
        .unwrap();
    let nonce = credentials
        .issue_browser_nonce(launcher.expose_secret(), ORIGIN, &[TokenScope::Read], TTL)
        .unwrap()
        .unwrap();
    assert!(credentials.revoke_token(&launcher.token_id).unwrap());
    assert!(
        credentials
            .redeem_browser_nonce(nonce.expose_secret(), "desktop-1", ORIGIN)
            .unwrap()
            .is_none()
    );
}
