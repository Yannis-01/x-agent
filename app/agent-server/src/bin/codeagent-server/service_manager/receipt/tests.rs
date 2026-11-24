use super::*;

#[test]
fn receipt_only_persists_a_digest_and_refuses_to_replace_it() {
    let directory = tempfile::tempdir().unwrap();
    let receipt = Receipt::new(directory.path());
    let expected = digest(b"public startup configuration");
    let other = digest(b"different public startup configuration");
    assert!(receipt.load().unwrap().is_none());
    receipt.publish(&expected).unwrap();
    receipt.publish(&expected).unwrap();
    assert!(receipt.publish(&other).is_err());
    assert_eq!(std::fs::read_to_string(&receipt.0).unwrap(), expected);
    receipt.remove(&expected).unwrap();
    assert!(receipt.load().unwrap().is_none());
}
