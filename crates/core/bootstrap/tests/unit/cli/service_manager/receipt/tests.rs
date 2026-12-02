use super::*;

#[test]
fn receipt_only_persists_a_digest_and_refuses_to_replace_it() {
    let directory = tempfile::tempdir().unwrap();
    let receipt = Receipt::new(directory.path());
    let expected = Registration {
        digest: digest(b"public startup configuration"),
        release_root: None,
    };
    let other = Registration {
        digest: digest(b"different public startup configuration"),
        release_root: None,
    };
    assert!(receipt.load().unwrap().is_none());
    receipt.publish(&expected).unwrap();
    receipt.publish(&expected).unwrap();
    assert!(receipt.publish(&other).is_err());
    assert_eq!(
        std::fs::read_to_string(receipt.0.join(DIRECT_RECEIPT)).unwrap(),
        expected.digest,
    );
    receipt.remove(&expected).unwrap();
    assert!(receipt.load().unwrap().is_none());
}

#[test]
fn release_receipt_pins_the_root_and_rejects_a_conflicting_legacy_receipt() {
    let work = tempfile::tempdir().unwrap();
    let receipt = Receipt::new(work.path());
    let expected = Registration {
        digest: digest(b"stable launcher"),
        release_root: Some(work.path().join("CodeAgent Release")),
    };
    receipt.publish(&expected).unwrap();
    assert_eq!(receipt.load().unwrap().as_ref(), Some(&expected));
    fs::write(receipt.0.join(DIRECT_RECEIPT), &expected.digest).unwrap();
    assert!(receipt.load().is_err());
    assert!(receipt.remove(&expected).is_err());
    assert!(receipt.0.join(RELEASE_RECEIPT).is_file());
}
