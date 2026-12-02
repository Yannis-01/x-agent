#![cfg(not(windows))]

use base64::{Engine, engine::general_purpose::STANDARD};
use codeagent_sdk::crypto::{CryptoError, clean, decrypt, encrypt, exists};
use std::{fs, path::Path, process::Command};

#[test]
fn credentials_round_trip_and_use_the_expected_shards() {
    let config = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "credential_storage_child", "--nocapture"])
        .env("CODEAGENT3_CONFIG_DIR", config.path())
        .env("CODEAGENT_SDK_CRYPTO_CHILD", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[tokio::test]
async fn credential_storage_child() {
    if std::env::var_os("CODEAGENT_SDK_CRYPTO_CHILD").is_none() {
        return;
    }
    let root = Path::new(&std::env::var_os("CODEAGENT3_CONFIG_DIR").unwrap()).join("secure");
    let id = encrypt("fixture-token").await.unwrap();
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
    assert!(exists(&id).await.unwrap());
    assert_eq!(decrypt(&id).await.unwrap(), "fixture-token");
    let read = |file| {
        let encoded = fs::read(root.join(file)).unwrap();
        serde_json::from_slice::<serde_json::Value>(&STANDARD.decode(encoded).unwrap()).unwrap()
    };
    for (path, size) in [
        ("mapper/config.txt", 16),
        ("icons/base.svg", 32),
        ("mock-tools/get-message.js", 16),
    ] {
        assert_eq!(
            STANDARD
                .decode(read(path)[&id].as_str().unwrap())
                .unwrap()
                .len(),
            size
        );
    }
    let ciphertext = read("images/config-base.png");
    let lengths: Vec<_> = ciphertext[&id]
        .as_str()
        .unwrap()
        .split(':')
        .map(str::len)
        .collect();
    assert_eq!(lengths, [32, 32, "fixture-token".len() * 2]);
    assert!(!root.join("request-utils/base.js").exists());
    clean(&id).await.unwrap();
    assert!(!exists(&id).await.unwrap());
    assert!(matches!(decrypt(&id).await, Err(CryptoError::Missing)));
}
