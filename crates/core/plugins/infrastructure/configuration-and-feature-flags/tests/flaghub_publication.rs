use codeagent_plugin_configuration_and_feature_flags::feature_flags::{
    ProcessOptions, RefreshOutcome, config_from_process,
};
use core_contracts::{feature_flags::FeatureAttributes, identity::AccountIdentity};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};
use tokio::sync::watch;

const CHILD: &str = "CODEAGENT_TEST_FLAG_PUBLICATION_CHILD";
const CACHE: &str = r#"{"version":1,"features":{"preview":{"defaultValue":"false","valueType":"boolean","rules":[]}}}"#;
const CONFIG: &str = r#"{"data":{"version":2,"features":{"preview":{"defaultValue":"true","valueType":"boolean","rules":[]}}}}"#;

#[tokio::test]
async fn stale_account_cannot_publish_a_valid_flaghub_response() {
    if env::var_os(CHILD).is_none() {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "stale_account_cannot_publish_a_valid_flaghub_response",
            ])
            .env(CHILD, "1")
            .env_remove("FF_API_BASE_URL")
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
    let base_url = format!("http://{}/enterprise/", listener.local_addr().unwrap());
    let (finished, requests_served) = mpsc::channel();
    let server = thread::spawn(move || {
        for (route, body) in [
            ("/enterprise/ff/config/version", r#"{"data":2}"#),
            ("/enterprise/ff/config", CONFIG),
        ]
        .into_iter()
        .cycle()
        .take(4)
        {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut headers = BufReader::new(&socket).lines();
            assert_eq!(
                headers.next().unwrap().unwrap(),
                format!("GET {route} HTTP/1.1")
            );
            for header in headers {
                if header.unwrap().is_empty() {
                    break;
                }
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            )
            .unwrap();
        }
        finished.send(()).unwrap();
    });

    let directory = tempfile::tempdir().unwrap();
    let cache = directory.path().join("feature-flag-cache.json");
    fs::write(&cache, CACHE).unwrap();
    let provider = config_from_process(ProcessOptions {
        enterprise_base_url: Some(base_url),
        sdk_key: Some("fixture-key".into()),
        cache_path: Some(cache.clone()),
        ..ProcessOptions::default()
    })
    .provider
    .unwrap();
    let evaluate = || {
        provider
            .evaluate("preview", &FeatureAttributes::new())
            .unwrap()
            .is_on()
    };
    assert!(!evaluate());

    let identity = |user: &str| AccountIdentity::new(user.into(), String::new(), Some(user.into()));
    let (publisher, mut account) = watch::channel(identity("old-fixture"));
    let stale = account.clone();
    publisher.send_replace(identity("current-fixture"));
    account.borrow_and_update();

    assert_eq!(
        provider
            .refresh_for_account(Some("old-fixture"), true, Some(&stale))
            .await,
        RefreshOutcome::Unchanged,
    );
    assert!(!evaluate());
    assert_eq!(fs::read(&cache).unwrap(), CACHE.as_bytes());

    assert_eq!(
        provider
            .refresh_for_account(Some("current-fixture"), true, Some(&account))
            .await,
        RefreshOutcome::Updated,
    );
    assert!(evaluate());
    let saved: Value = serde_json::from_slice(&fs::read(cache).unwrap()).unwrap();
    assert_eq!(saved["version"], json!(2_u64));
    requests_served
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    server.join().unwrap();
}
