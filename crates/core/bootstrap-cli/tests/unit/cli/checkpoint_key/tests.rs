use super::*;

#[test]
fn credential_must_be_an_exact_nonzero_32_byte_hex_value() {
    let valid = "12ab".repeat(16);
    assert!(decode(&valid).is_ok());
    assert!(decode(&valid.to_ascii_uppercase()).is_ok());
    for invalid in [
        String::new(),
        "g1".repeat(32),
        "12".repeat(31),
        "12".repeat(33),
        format!(" {valid}"),
        "00".repeat(32),
    ] {
        let Err(error) = decode(&invalid) else {
            panic!("malformed credential accepted");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "invalid checkpoint signing credential");
    }
}
