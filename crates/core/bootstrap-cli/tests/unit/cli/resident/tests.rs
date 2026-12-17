use super::*;

/// UT: A discovery record is usable only after the authenticated readiness reply.
#[test]
fn ut_discovery_requires_authenticated_readiness() {
    use std::io::{BufRead, BufReader};
    for (status, ready) in [(204, true), (401, false), (404, false), (503, false)] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "GET /api/v2/host/headless HTTP/1.1\r\n");
            let mut authorized = false;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                authorized |= line == "Authorization: Bearer fixture-token\r\n";
            }
            assert!(authorized);
            socket.write_all(format!("HTTP/1.1 {status} fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
        });
        assert_eq!(
            authenticated_ready(&Grant {
                address,
                token: "fixture-token".into(),
                expiry: i64::MAX
            }),
            ready
        );
        server.join().unwrap();
    }
}

#[test]
fn ut_refresh_retries_slow_probe_within_the_original_deadline() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (_stalled, _) = listener.accept().unwrap();
        let (mut socket, _) = listener.accept().unwrap();
        use std::io::Read;
        let mut bytes = [0; 512];
        assert!(socket.read(&mut bytes).unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .unwrap();
    });
    assert!(ready_with_budget(
        &Grant {
            address,
            token: "test".into(),
            expiry: i64::MAX
        },
        Duration::from_secs(3)
    ));
    server.join().unwrap();
}

#[test]
fn ut_compatible_release_policy_never_overrides_schema_or_protocol() {
    let mut installed = Release::installed();
    let mut old = Release::installed();
    old.version = "0.0.0".to_owned();
    installed.restart_on_compatible_update = false;
    assert!(!installed.requires_switch(&old));
    installed.restart_on_compatible_update = true;
    assert!(installed.requires_switch(&old));
    installed.restart_on_compatible_update = false;
    old.protocol += 1;
    assert!(installed.requires_switch(&old));
    old.protocol = installed.protocol;
    old.schema = "old".to_owned();
    assert!(installed.requires_switch(&old));
}

#[test]
fn packaging_and_policy_are_independent_of_protocol_and_storage_compatibility() {
    let mut installed = Release::installed();
    installed.build = Some("new".into());
    let mut running = Release::installed();
    running.build = Some("old".into());
    for restart in [false, true] {
        installed.restart_on_compatible_update = restart;
        assert_eq!(installed.requires_switch(&running), restart);
        running.protocol += 1;
        assert!(installed.requires_switch(&running));
        running.protocol -= 1;
        running.schema.push('x');
        assert!(installed.requires_switch(&running));
        running.schema.pop();
        running.execution_epoch = 0;
        assert!(installed.requires_switch(&running));
        running.execution_epoch = installed.execution_epoch;
    }
    let mut record = serde_json::to_value(&running).unwrap();
    record.as_object_mut().unwrap().remove("build");
    let legacy: Release = serde_json::from_value(record).unwrap();
    assert!(!installed.requires_switch(&legacy));
}

#[tokio::test]
async fn logout_rotates_only_the_current_resident_grant_and_device_revocation_wins() {
    use core_bootstrap_runtime::device_credentials::{TokenScope, token_digest};
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let issuer = LauncherCredentials::resident(&service, "rotation-fixture")
        .unwrap()
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    let discovery = Discovery {
        dir: directory.path().to_owned(),
        cipher: Cipher::new(&[3; 32], "directory".into()),
        current: Mutex::new(None),
    };
    issuer
        .issue(|address, token, expiry| {
            discovery.publish(&Record {
                grant: Some(Grant {
                    address,
                    token: token.into(),
                    expiry,
                }),
                boot_id: Some("boot".into()),
                release: Some(Release::installed()),
                browser_issuer: Some("preserved".into()),
                stop: "ab".repeat(32),
            })
        })
        .unwrap();
    let token = || {
        let record = discovery.cipher.read(directory.path()).unwrap().unwrap();
        assert_eq!(record.browser_issuer.as_deref(), Some("preserved"));
        assert_eq!(record.boot_id.as_deref(), Some("boot"));
        record.grant.unwrap().token
    };
    let original = token();
    discovery.rotate_revoked("other", &issuer).unwrap();
    assert!(original == token());
    assert!(credentials.revoke_presented(&original).unwrap());
    let old = token_digest(&original);
    discovery.rotate_revoked(&old, &issuer).unwrap();
    let fresh = token();
    assert!(fresh != original);
    assert!(
        credentials
            .authenticate(&original, TokenScope::Read)
            .unwrap()
            .is_none()
    );
    assert!(
        credentials
            .authenticate(&fresh, TokenScope::Read)
            .unwrap()
            .is_some()
    );
    discovery.rotate_revoked(&old, &issuer).unwrap();
    assert!(fresh == token());
    assert!(credentials.revoke_device(issuer.device_id()).unwrap());
    assert!(
        discovery
            .rotate_revoked(&token_digest(&fresh), &issuer)
            .is_err()
    );
    assert!(
        credentials
            .authenticate(&fresh, TokenScope::Read)
            .unwrap()
            .is_none()
    );
    assert!(fresh == token());
    drop(discovery);
    drop(issuer);
    service.serve_until(async {}).await.unwrap();
}
