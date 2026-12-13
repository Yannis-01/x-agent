use super::*;

#[test]
fn only_the_live_instance_and_matching_directory_key_can_open_discovery() {
    let root = tempfile::tempdir().unwrap();
    let cipher = Cipher::new(&[3; 32], "first-directory".into());
    let record = Record {
        boot_id: None,
        browser_issuer: None,
        release: None,
        grant: Some(Grant {
            address: "127.0.0.1:4321".parse().unwrap(),
            token: "private-test-grant".into(),
            expiry: 100,
        }),
        stop: "ab".repeat(32),
    };
    let held = cipher.publish(root.path(), &record).unwrap();
    assert_eq!(
        cipher
            .read(root.path())
            .unwrap()
            .unwrap()
            .grant
            .as_ref()
            .unwrap()
            .token,
        record.grant.as_ref().unwrap().token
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
            .windows(record.grant.as_ref().unwrap().token.len())
            .any(|s| s == record.grant.as_ref().unwrap().token.as_bytes())
    );
    drop(held);
    assert!(cipher.read(root.path()).unwrap().is_none());
}

#[test]
fn rotating_a_live_record_never_transfers_authority_to_an_old_lease() {
    let directory = tempfile::tempdir().unwrap();
    let cipher = Cipher::new(&[5; 32], "rotate".into());
    let record = |token: &str| Record {
        boot_id: Some("same-owner".into()),
        browser_issuer: None,
        release: None,
        grant: Some(Grant {
            address: "127.0.0.1:4321".parse().unwrap(),
            token: token.into(),
            expiry: i64::MAX,
        }),
        stop: "ac".repeat(32),
    };
    let old = cipher
        .publish(directory.path(), &record("original"))
        .unwrap();
    let fresh = cipher.publish(directory.path(), &record("fresh")).unwrap();
    assert!(
        cipher
            .read(directory.path())
            .unwrap()
            .unwrap()
            .grant
            .unwrap()
            .token
            == "fresh"
    );
    drop(fresh);
    assert!(cipher.read(directory.path()).unwrap().is_none());
    drop(old);
}
