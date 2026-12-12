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
