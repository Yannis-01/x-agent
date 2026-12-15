use super::*;
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
};

#[path = "plugins/offline.rs"]
mod offline;

#[tokio::test]
async fn plugin_inventory_reports_an_unconfigured_catalog_after_authentication() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    assert!(
        get(addr, "/api/v1/plugins", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let response = get(addr, "/api/v1/plugins", &auth).await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.contains("\"configured\":false"));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn cli_serves_installed_plugin_inventory_from_the_data_directory() {
    let directory = tempfile::tempdir().unwrap();
    let mut child = start_server(directory.path());
    let stdout = child.0.stdout.take().unwrap();
    let (listening, listener) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = listening.send(result);
    });
    let line = timeout(Duration::from_secs(5), listener)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("CodeAgent listening on http://")
        .unwrap()
        .parse()
        .unwrap();

    let plugins = directory.path().join("plugins");
    assert!(plugins.is_dir());
    assert!(
        get(addr, "/api/v1/plugins", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let response = get(addr, "/api/v1/plugins", &auth).await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.contains("cache-control: no-store"));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({"configured": true, "verified": [], "rejected": []})
    );

    // 已发布版本使用稳定的目录键诊断，响应不包含本机安装路径。
    let directory_key = format!("plugin-{}", "0".repeat(64));
    std::fs::create_dir(plugins.join(&directory_key)).unwrap();
    let response = get(addr, "/api/v1/plugins", &auth).await;
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({
            "configured": true,
            "verified": [],
            "rejected": [{ "directory_key": directory_key, "kind": "corrupt_installation" }]
        })
    );
}

#[tokio::test]
async fn cli_rejects_an_invalid_plugin_directory_before_readiness() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("plugins"), b"not a directory").unwrap();
    let mut child = start_server(directory.path());
    let status = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!status.success());
    let status = core_bootstrap::StatusFile::new(directory.path())
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(
        status.reason_code,
        core_bootstrap::ReasonCode::InvalidConfiguration
    );
    assert_eq!(status.last_successful_start, None);
}

struct ServerChild(Child);

impl Drop for ServerChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(data_dir: &Path) -> ServerChild {
    ServerChild(
        Command::new(env!("CARGO_BIN_EXE_codeagent"))
            .arg("--data-dir")
            .arg(data_dir)
            .args(["--bind", "127.0.0.1:0"])
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            // 进程启动环境不能覆盖构建时的公钥配置。
            .env("CODEAGENT_PLUGIN_TRUSTED_KEYS", "ignore runtime value")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    )
}
