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
