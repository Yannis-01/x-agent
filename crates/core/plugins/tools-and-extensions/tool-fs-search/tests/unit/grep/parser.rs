use super::*;
#[test]
fn complete_transport_cannot_hide_missing_or_malformed_file_records() {
    let cwd = std::env::current_dir().unwrap();
    for text in [
        "{\"type\":\"summary\",\"data\":{}}",
        "{\"type\":\"begin\",\"data\":{\"path\":{\"text\":\"a\"}}}\n{\"type\":\"summary\",\"data\":{}}\n",
        "{\"type\":\"match\",\"data\":{\"path\":{\"text\":\"a\"},\"line_number\":1,\"lines\":{\"text\":\"secret\"}}}\n{\"type\":\"summary\",\"data\":{}}\n",
        "{\"type\":\"summary\",\"data\":{}}\n{\"type\":\"summary\",\"data\":{}}\n",
        "not json\n",
    ] {
        assert!(parse(text.as_bytes(), &cwd).is_err());
    }
    assert!(parse(&[255, b'\n'], &cwd).is_err());
}
