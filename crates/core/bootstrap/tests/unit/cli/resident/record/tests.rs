use super::*;

#[test]
fn only_the_live_instance_and_matching_directory_key_can_open_discovery() {
    let root = tempfile::tempdir().unwrap();
    let cipher = Cipher::new(&[3; 32], "first-directory".into());
    let record = Record {
        boot_id: None,
        browser_issuer: None,
        release: None,
        grant: Grant {
            address: "127.0.0.1:4321".parse().unwrap(),
            token: "private-test-grant".into(),
            expiry: 100,
        },
        stop: "ab".repeat(32),
    };
    let held = cipher.publish(root.path(), &record).unwrap();
    assert_eq!(
        cipher.read(root.path()).unwrap().unwrap().grant.token,
        record.grant.token
    );
    assert!(
        Cipher::new(&[3; 32], "other-directory".into())
            .read(root.path())
            .is_err()
    );
    assert!(
        Cipher::new(&[4; 32], "first-directory".into())
            .read(root.path())
            .is_err()
    );
    let disk = std::fs::read(root.path().join(RECORD)).unwrap();
    assert!(
        !disk
            .windows(record.grant.token.len())
            .any(|s| s == record.grant.token.as_bytes())
    );
    drop(held);
    assert!(cipher.read(root.path()).unwrap().is_none());
}
