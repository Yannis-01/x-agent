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

#[test]
fn attempt_timers_are_bounded_by_the_callers_remaining_budget() {
    let secs = Duration::from_secs;
    let defaults = attempt_timers(secs(3600), true, (None, None));
    assert_eq!(defaults.first_token, secs(300));
    assert_eq!(defaults.stream_idle, secs(300));
    assert_eq!(defaults.end_to_end, secs(3600));
    assert_eq!(defaults.connect, secs(1800));
    assert_eq!(
        attempt_timers(secs(3600), false, (None, None)).end_to_end,
        secs(1800)
    );
    assert_eq!(
        attempt_timers(secs(3600), true, (None, Some(secs(2100)))).end_to_end,
        secs(2100)
    );
    let custom = attempt_timers(secs(900), true, (Some(secs(20)), Some(secs(650))));
    assert_eq!(custom.first_token, secs(20));
    assert_eq!(custom.stream_idle, secs(20));
    assert_eq!(custom.end_to_end, secs(650));
    for limit in [secs(0), secs(8)] {
        let capped = attempt_timers(limit, true, (None, Some(secs(3000))));
        assert_eq!(
            capped,
            TimerSet {
                connect: limit,
                first_token: limit,
                stream_idle: limit,
                end_to_end: limit
            }
        );
    }
}
