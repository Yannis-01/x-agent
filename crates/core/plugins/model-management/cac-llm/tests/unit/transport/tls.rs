use super::*;

fn extra_ca() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/model-gateway-ca.pem"
    ))
}

#[test]
fn retains_usable_native_roots_when_the_store_contains_a_bad_entry() {
    let mut native = CertificateResult::default();
    native.certs.extend(
        CertificateDer::pem_file_iter(extra_ca())
            .unwrap()
            .map(Result::unwrap),
    );
    native.certs.push(CertificateDer::from(vec![0, 1, 2]));
    let roots = root_store(native, None, true).unwrap();
    assert_eq!(roots.len(), 1);
}

#[test]
fn uses_public_roots_only_when_fallback_is_allowed_and_no_root_is_available() {
    let roots = root_store(CertificateResult::default(), None, true).unwrap();
    assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
    let err = root_store(CertificateResult::default(), None, false).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn loads_an_explicit_ca_bundle_without_requiring_public_roots() {
    let roots = root_store(CertificateResult::default(), Some(extra_ca()), false).unwrap();
    assert_eq!(roots.len(), 1);
}
