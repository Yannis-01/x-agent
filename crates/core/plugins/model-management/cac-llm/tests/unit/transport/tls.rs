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

#[test]
fn unusable_platform_roots_respect_explicit_trust_restrictions() {
    for allow_fallback in [true, false] {
        let mut native = CertificateResult::default();
        native.certs.push(CertificateDer::from(vec![0, 1, 2]));
        let roots = root_store(native, None, allow_fallback);
        if allow_fallback {
            assert_eq!(roots.unwrap().len(), webpki_roots::TLS_SERVER_ROOTS.len());
        } else {
            assert_eq!(roots.unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }
}

#[cfg(windows)]
#[test]
fn read_only_windows_roots_are_used_without_public_fallback_when_available() {
    let native = windows_roots();
    let mut expected = RootCertStore::empty();
    expected.add_parsable_certificates(native.certs.clone());
    let roots = root_store(native, None, true).unwrap();
    let count = if expected.is_empty() {
        webpki_roots::TLS_SERVER_ROOTS.len()
    } else {
        expected.len()
    };
    assert_eq!(roots.len(), count);
}
