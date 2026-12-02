use codeagent_plugin_configuration_and_feature_flags::{
    FeatureFlagsPlugin,
    feature_flags::{ProcessOptions, config_from_process},
};
use cordis_plugin_sdk::Runtime;
use core_services::base::feature_flags::FeatureFlagSdk;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const CHILD: &str = "CODEAGENT_TEST_PROJECT_KEY_REFRESH_CHILD";
const PROJECT_KEY: &str = "fixture-project-key";
const CACHE: &str = r#"{"version":1,"features":{"preview":{"defaultValue":"false","valueType":"boolean","rules":[]}}}"#;
const CONFIG: &str = r#"{"data":{"version":2,"features":{"preview":{"defaultValue":"true","valueType":"boolean","rules":[]}}}}"#;
const DEADLINE: Duration = Duration::from_secs(6);

#[tokio::test]
async fn refresh_uses_only_the_project_key() {
    if env::var_os(CHILD).is_none() {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "refresh_uses_only_the_project_key"])
            .env(CHILD, "1")
            .env_remove("FF_API_BASE_URL")
            .env("FF_SDK_KEY", "ignored-environment-key")
            .env("CODEAGENT3_X_AUTH_TOKEN", "ignored-login-token")
            .env("CODEAGENT3_INTERNAL_FC_OVERRIDES", "{}")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base_url = format!("http://{}/enterprise/", listener.local_addr().unwrap());
    let (release, pending) = mpsc::channel();
    let server = thread::spawn(move || {
        for (route, body) in [
            ("/enterprise/ff/config/version", r#"{"data":2}"#),
            ("/enterprise/ff/config?version=1", CONFIG),
        ] {
            let mut socket = accept(&listener);
            socket.set_read_timeout(Some(DEADLINE)).unwrap();
            socket.set_write_timeout(Some(DEADLINE)).unwrap();
            verify_request(&socket, route);
            if body == CONFIG {
                pending.recv_timeout(DEADLINE).unwrap();
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            )
            .unwrap();
        }
    });

    let directory = tempfile::tempdir().unwrap();
    let cache = directory.path().join("feature-flag-cache.json");
    fs::write(&cache, CACHE).unwrap();
    let config = config_from_process(ProcessOptions {
        enterprise_base_url: Some(base_url),
        sdk_key: Some(PROJECT_KEY.into()),
        cache_path: Some(cache.clone()),
        refresh_interval: Some(Duration::ZERO),
        ..ProcessOptions::default()
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = ctx.plugin(FeatureFlagsPlugin, config).await.unwrap();
    let flags = ctx.lookup_service::<FeatureFlagSdk>().unwrap();
    let mut revision = flags.subscribe();
    assert!(!flags.is_on("preview"));
    tokio::time::timeout(DEADLINE, revision.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*revision.borrow_and_update(), 1);
    release.send(()).unwrap();
    tokio::time::timeout(DEADLINE, revision.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*revision.borrow_and_update(), 2);
    assert!(flags.is_on("preview"));
    let saved: Value = serde_json::from_slice(&fs::read(cache).unwrap()).unwrap();
    assert_eq!(saved["version"], json!(2));
    plugin.dispose().await.unwrap();
    server.join().unwrap();
}

fn accept(listener: &TcpListener) -> TcpStream {
    let end = Instant::now() + DEADLINE;
    loop {
        match listener.accept() {
            Ok((stream, _)) => return stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < end => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("FlagHub fixture accept failed: {error}"),
        }
    }
}

fn verify_request(socket: &TcpStream, route: &str) {
    let mut headers = BufReader::new(socket).lines();
    assert_eq!(
        headers.next().unwrap().unwrap(),
        format!("GET {route} HTTP/1.1")
    );
    let mut authorized = false;
    for header in headers {
        let header = header.unwrap();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        assert!(!name.eq_ignore_ascii_case("x-auth-token"));
        if name.eq_ignore_ascii_case("authorization") {
            assert_eq!(value.trim(), format!("Bearer {PROJECT_KEY}"));
            authorized = true;
        }
    }
    assert!(authorized);
}
