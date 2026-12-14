use super::*;

fn fixture_client() -> io::Result<HttpsClient> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(rustls::RootCertStore::empty())
    .with_no_client_auth();
    Ok(https_client_with_config(config))
}

#[tokio::test]
async fn gateway_clones_share_one_lazy_client_and_retry_failed_initialization() {
    let gateway = https_client();
    let (GatewayClient::Https(first), GatewayClient::Https(second)) = (&gateway, gateway.clone())
    else {
        panic!("expected an HTTPS gateway");
    };
    assert!(!first.initialized());
    let failure = shared_client(first, || Err(io::ErrorKind::NotFound.into()))
        .await
        .unwrap_err();
    assert_eq!(failure.to_public_error().code, "network");
    assert!(!second.initialized());

    let caller = std::thread::current().id();
    let build = move || {
        assert_ne!(caller, std::thread::current().id());
        fixture_client()
    };
    let (a, b) = tokio::join!(shared_client(first, build), shared_client(&second, build));
    assert!(std::ptr::eq(a.unwrap(), b.unwrap()));
    shared_client(first, || panic!("reused client must not be rebuilt"))
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelled_request_is_rejected_before_sending_on_the_shared_client() {
    let gateway = https_client();
    let GatewayClient::Https(slot) = &gateway else {
        unreachable!()
    };
    shared_client(slot, fixture_client).await.unwrap();
    let request = Request::get("https://localhost/")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let failure = gateway
        .request(request, || Err(ErrorCategory::Cancelled))
        .await
        .unwrap_err();
    assert_eq!(failure.category, ErrorCategory::Cancelled);
}

#[test]
fn certificate_errors_keep_the_public_network_failure_contract() {
    let error = io::Error::new(
        io::ErrorKind::InvalidData,
        rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
    );
    assert_eq!(connection_failure(&error).to_public_error().code, "network");
}
