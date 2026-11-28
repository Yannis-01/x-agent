use super::*;

#[test]
fn stdin_accepts_one_bounded_ascii_credential() {
    assert_eq!(
        &*read_bytes(&b"private-value\r\n"[..]).unwrap(),
        b"private-value"
    );
    assert!(read_bytes(&b"first\nsecond\n"[..]).is_err());
    assert!(read_bytes(&vec![b'x'; MAX_MODEL_CREDENTIAL_BYTES + 1][..]).is_err());
}
