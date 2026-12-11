//! 黑盒：真实回环服务 + 真实 JSONL 转录文件，验证子代理会话的落点、恢复与删除。
//!
//! 与 `local_service.rs` 的做法一致：以客户端的方式驱动真实的 `LocalService`（生产组合根、
//! 真实 `transcript-jsonl` 后端、真实磁盘），只通过公开 HTTP 端点与磁盘文件做断言，不触碰
//! 被测 crate 的内部类型。
//!
//! 覆盖：`POST /api/v2/session` 带 `parentId` 建子代理会话 → 转录落在父会话目录的 `subagents/`
//! 下；会话列表不含子代理会话；进程重启后仍能按会话 ID 读回；删除父会话连带清掉子代理转录。

use core_bootstrap::LocalService;
use serde_json::Value;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const TOKEN: &str = "session-subagent-transcript-blackbox";
const PARENT: &str = "11111111-1111-4111-8111-111111111111";
const CHILD: &str = "22222222-2222-4222-8222-222222222222";

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

/// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
async fn request(addr: SocketAddr, method: &str, uri: &str, body: &str) -> String {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    socket
        .write_all(
            format!(
                "{method} {uri} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\n\
                 Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    timeout(
        Duration::from_secs(10),
        socket.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    response
}

fn status_line(response: &str) -> &str {
    response.lines().next().unwrap_or_default()
}

fn json_body(response: &str) -> Value {
    let status = status_line(response);
    let (_, body) = response
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("no body in response: {status}\n{response}"));
    serde_json::from_str(body).unwrap_or_else(|error| panic!("bad json ({error}): {body}"))
}

/// 递归收集目录下的 `.jsonl` 文件。
fn transcripts(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                found.push(path);
            }
        }
    }
    found
}

fn has_segment(path: &Path, segment: &str) -> bool {
    path.components()
        .any(|part| part.as_os_str() == std::ffi::OsStr::new(segment))
}

fn file_named(files: &[PathBuf], name: &str) -> Option<PathBuf> {
    files
        .iter()
        .find(|file| file.file_name().and_then(|value| value.to_str()) == Some(name))
        .cloned()
}

struct Running {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    job: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Running {
    async fn start(data: &Path) -> Self {
        let service = LocalService::open(data, loopback(), TOKEN).await.unwrap();
        let addr = service.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let job = tokio::spawn(service.serve_until(async {
            let _ = stopped.await;
        }));
        Self { addr, stop, job }
    }

    async fn shutdown(self) {
        self.stop.send(()).unwrap();
        timeout(Duration::from_secs(10), self.job)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn subagent_session_transcript_lands_under_the_parent_and_survives_restart() {
    let data = tempfile::tempdir().unwrap();
    let work = data.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let directory = work.to_string_lossy();
    let service = Running::start(data.path()).await;

    // 父会话与子代理会话都经真实 HTTP 创建：子会话只带 `parentId`。
    let created = request(
        service.addr,
        "POST",
        &format!("/api/v2/session?directory={directory}"),
        &format!(r#"{{"sessionId":"{PARENT}"}}"#),
    )
    .await;
    assert!(
        status_line(&created).starts_with("HTTP/1.1 200"),
        "{created}"
    );
    assert_eq!(json_body(&created)["id"], PARENT);

    let child = request(
        service.addr,
        "POST",
        &format!("/api/v2/session?directory={directory}"),
        &format!(r#"{{"sessionId":"{CHILD}","parentId":"{PARENT}"}}"#),
    )
    .await;
    assert!(status_line(&child).starts_with("HTTP/1.1 200"), "{child}");
    assert_eq!(json_body(&child)["id"], CHILD);

    // 落盘：子代理会话的转录在父会话目录的 `subagents/agent-{child}.jsonl`，没有自己的主文件。
    let files = transcripts(data.path());
    let child_file = file_named(&files, &format!("agent-{CHILD}.jsonl"))
        .unwrap_or_else(|| panic!("missing subagent transcript, files: {files:?}"));
    assert!(
        has_segment(&child_file, PARENT),
        "子代理转录应挂在父会话目录下：{}",
        child_file.display()
    );
    assert!(
        file_named(&files, &format!("{PARENT}.jsonl")).is_some(),
        "父会话保留自己的主文件：{files:?}"
    );
    assert!(
        file_named(&files, &format!("{CHILD}.jsonl")).is_none(),
        "子代理会话不建自己的主文件：{files:?}"
    );

    // 会话列表只扫主文件：子代理会话不出现，父会话出现。
    let listed = json_body(&request(service.addr, "GET", "/api/v2/session", "").await);
    let ids: Vec<&str> = listed
        .as_array()
        .expect("session list is an array")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(ids.contains(&PARENT), "父会话应出现在列表里：{ids:?}");
    assert!(!ids.contains(&CHILD), "子代理会话不应出现在列表里：{ids:?}");

    // 重启后按会话 ID 两级反查：内存登记表为空，只能从父目录找回来。
    service.shutdown().await;
    let restarted = Running::start(data.path()).await;
    let recovered = request(
        restarted.addr,
        "GET",
        &format!("/api/v2/session/{CHILD}"),
        "",
    )
    .await;
    assert!(
        status_line(&recovered).starts_with("HTTP/1.1 200"),
        "{recovered}"
    );
    assert_eq!(json_body(&recovered)["id"], CHILD);

    // 重启后按父会话精确定位：登记表为空时同样只按父会话目录推导，不回落到全项目扫描。
    let recovered_by_parent = request(
        restarted.addr,
        "GET",
        &format!("/api/v2/session/{CHILD}?parentSessionId={PARENT}"),
        "",
    )
    .await;
    assert!(
        status_line(&recovered_by_parent).starts_with("HTTP/1.1 200"),
        "{recovered_by_parent}"
    );
    let recovered_child = json_body(&recovered_by_parent);
    assert_eq!(recovered_child["id"], CHILD);
    assert_eq!(recovered_child["parentID"], PARENT);
    assert_eq!(recovered_child["parentType"], "parent");

    // 删除父会话：子代理转录随会话目录一并消失，子会话随后也查不到。
    let deleted = request(
        restarted.addr,
        "DELETE",
        &format!("/api/v2/session/{PARENT}"),
        "",
    )
    .await;
    assert!(
        status_line(&deleted).starts_with("HTTP/1.1 200"),
        "{deleted}"
    );
    let gone = timeout(Duration::from_secs(10), async {
        loop {
            let files = transcripts(data.path());
            if file_named(&files, &format!("agent-{CHILD}.jsonl")).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "删除父会话后子代理转录应消失");

    let missing = request(
        restarted.addr,
        "GET",
        &format!("/api/v2/session/{CHILD}"),
        "",
    )
    .await;
    assert!(
        status_line(&missing).starts_with("HTTP/1.1 404"),
        "{missing}"
    );

    restarted.shutdown().await;
}

#[tokio::test]
async fn subagent_session_queries_are_scoped_by_parent_and_listed_on_request() {
    let data = tempfile::tempdir().unwrap();
    let work = data.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let directory = work.to_string_lossy();
    let service = Running::start(data.path()).await;
    let other = "33333333-3333-4333-8333-333333333333";

    for body in [
        format!(r#"{{"sessionId":"{PARENT}"}}"#),
        format!(r#"{{"sessionId":"{CHILD}","parentId":"{PARENT}"}}"#),
    ] {
        let created = request(
            service.addr,
            "POST",
            &format!("/api/v2/session?directory={directory}"),
            &body,
        )
        .await;
        assert!(
            status_line(&created).starts_with("HTTP/1.1 200"),
            "{created}"
        );
    }

    // 详情：父会话对得上才返回，且响应带 parentType。
    let hit = request(
        service.addr,
        "GET",
        &format!("/api/v2/session/{CHILD}?parentSessionId={PARENT}"),
        "",
    )
    .await;
    assert!(status_line(&hit).starts_with("HTTP/1.1 200"), "{hit}");
    let child = json_body(&hit);
    assert_eq!(child["parentID"], PARENT);
    assert_eq!(child["parentType"], "parent");
    // 子代理会话的转录不在主扫描里，但大小与消息数仍取自它自己的文件。
    assert!(child["fileSize"].is_number(), "fileSize: {child}");
    assert!(child["messageCount"].is_number(), "messageCount: {child}");

    // 父会话对不上：404，不返回任何会话数据。
    let mismatched = request(
        service.addr,
        "GET",
        &format!("/api/v2/session/{CHILD}?parentSessionId={other}"),
        "",
    )
    .await;
    assert!(
        status_line(&mismatched).starts_with("HTTP/1.1 404"),
        "{mismatched}"
    );

    // 列表：缺省只有父会话，根会话的 parentType 是 root。
    let listed = json_body(&request(service.addr, "GET", "/api/v2/session", "").await);
    let items = listed.as_array().expect("session list is an array");
    assert!(items.iter().any(|item| item["id"] == PARENT), "{listed}");
    assert!(
        !items.iter().any(|item| item["id"] == CHILD),
        "默认列表不应包含子代理会话：{listed}"
    );
    let parent_item = items
        .iter()
        .find(|item| item["id"] == PARENT)
        .expect("parent session is listed");
    // 主转录会话没有可断言的形态：键省略（不猜 root / fork_root）。
    assert!(
        parent_item.get("parentType").is_none(),
        "主转录会话不应带 parentType：{parent_item}"
    );

    // 打开开关：父会话与子代理会话一起返回，子会话带父会话与形态。
    let with_sub = json_body(
        &request(
            service.addr,
            "GET",
            "/api/v2/session?withSubSession=true",
            "",
        )
        .await,
    );
    let items = with_sub.as_array().expect("session list is an array");
    let child_item = items
        .iter()
        .find(|item| item["id"] == CHILD)
        .unwrap_or_else(|| panic!("子代理会话应出现在列表里：{with_sub}"));
    assert_eq!(child_item["parentID"], PARENT);
    assert_eq!(child_item["parentType"], "parent");

    service.shutdown().await;
}

#[tokio::test]
async fn subagent_session_messages_are_scoped_by_the_parent_assertion() {
    let data = tempfile::tempdir().unwrap();
    let work = data.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let directory = work.to_string_lossy();
    let other = "33333333-3333-4333-8333-333333333333";
    let service = Running::start(data.path()).await;

    for body in [
        format!(r#"{{"sessionId":"{PARENT}"}}"#),
        format!(r#"{{"sessionId":"{CHILD}","parentId":"{PARENT}"}}"#),
    ] {
        let created = request(
            service.addr,
            "POST",
            &format!("/api/v2/session?directory={directory}"),
            &body,
        )
        .await;
        assert!(
            status_line(&created).starts_with("HTTP/1.1 200"),
            "{created}"
        );
    }

    // 重启：内存登记表为空，消息端点必须先按父会话断言定位子代理会话的转录。
    service.shutdown().await;
    let restarted = Running::start(data.path()).await;

    // 父会话对不上：按不存在处理。先测不匹配——命中会把会话登记进注册表，之后的断言就不再校验。
    let mismatched = request(
        restarted.addr,
        "GET",
        &format!("/api/v2/session/{CHILD}/message?parentSessionId={other}"),
        "",
    )
    .await;
    assert!(
        status_line(&mismatched).starts_with("HTTP/1.1 404"),
        "{mismatched}"
    );

    // 父会话对得上：200，返回这条子代理会话的消息视图。
    let messages = request(
        restarted.addr,
        "GET",
        &format!("/api/v2/session/{CHILD}/message?parentSessionId={PARENT}"),
        "",
    )
    .await;
    assert!(
        status_line(&messages).starts_with("HTTP/1.1 200"),
        "{messages}"
    );
    let body = json_body(&messages);
    assert!(body["data"].is_array(), "{body}");

    restarted.shutdown().await;
}
