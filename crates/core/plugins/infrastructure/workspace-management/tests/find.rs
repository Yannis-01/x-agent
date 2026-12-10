//! `find.files` 的 HTTP 接口：检索范围、匹配与排序、过滤、参数约束，以及代次退役。

mod support;

use codeagent_plugin_workspace_management::{Activation, FindCancellation, FindRequest};
use core_wire::requests::workspace::WorkspaceCreateRequest;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use support::{FakeSessions, Harness};
use tower::ServiceExt;

/// 启动运行时，并像宿主一样装配工作目录解析中间件。
async fn start(startup_directory: impl AsRef<Path>) -> Harness {
    let mut harness = support::start().await;
    harness.router = codeagent_plugin_http_server::middleware::apply(
        harness.router.clone(),
        Some(Arc::from(startup_directory.as_ref())),
        |request, next| next.run(request),
        |_, _| {},
    );
    harness
}

/// 在根目录下创建一个子目录。
fn directory(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir(&path).expect("directory");
    path
}

/// 在根目录下创建一个空文件，连同缺失的父目录。
fn file(root: &Path, relative: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("parent directory")).expect("directories");
    std::fs::write(path, "").expect("file");
}

/// 对查询参数值做百分号编码；路径里的分隔符和盘符不能直接放进 URI。
fn encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

async fn send(
    harness: &Harness,
    uri: &str,
    header: Option<&Path>,
) -> (axum::http::StatusCode, Value) {
    let mut request = axum::http::Request::builder().uri(uri);
    if let Some(directory) = header {
        let value = encode(&directory.to_string_lossy());
        request = request.header("x-codeagent-directory", value);
    }
    let mut request = request
        .body(axum::body::Body::empty())
        .expect("valid request");
    request
        .extensions_mut()
        .insert(core_runtime_services::http_server::RequestPrincipal::Launcher);
    let response = harness
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn text(directory: &Path) -> String {
    directory.to_string_lossy().into_owned()
}

/// SDV for find.files ranking.
/// # Brief
/// Search a tree where the keyword appears in file names at several depths, in a file name prefix,
/// inside a file name and only in a directory name, then check the order over both API versions.
#[tokio::test]
async fn find_files_ranks_name_matches_before_path_matches_in_both_api_versions() {
    let outside = tempfile::tempdir().expect("outside");
    let harness = start(outside.path()).await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let tree = support::directory(&harness, "tree");
    for relative in [
        "README.md",
        "lib/deep/index.ts",
        "indexing/src/main.rs",
        "src/indexer.ts",
        "src/myindex.ts",
        "docs/Indexing.md",
        "docs/guide/index.md",
        "src/index.ts",
        "index.ts",
    ] {
        file(&tree, relative);
    }
    // 完全相同 > 文件名前缀（先按路径深浅、再按路径排序）> 文件名包含 > 仅路径包含。
    let ranked = [
        "index.ts",
        "docs/Indexing.md",
        "src/index.ts",
        "src/indexer.ts",
        "docs/guide/index.md",
        "lib/deep/index.ts",
        "src/myindex.ts",
        "indexing/src/main.rs",
    ];

    for prefix in ["/api/v1", "/api/v2"] {
        let (status, body) = send(
            &harness,
            &format!(
                "{prefix}/find/file?query=index&directory={}",
                encode(&text(&tree))
            ),
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!(ranked),
            "paths are relative and use forward separators"
        );

        // 匹配不区分大小写。
        let (_, body) = send(
            &harness,
            &format!(
                "{prefix}/find/file?query=INDEX&directory={}",
                encode(&text(&tree))
            ),
            None,
        )
        .await;
        assert_eq!(body, json!(ranked));
    }
    let (_, body) = send(
        &harness,
        &format!(
            "/api/v2/find/file?query=unmatched&directory={}",
            encode(&text(&tree))
        ),
        None,
    )
    .await;
    assert_eq!(body, json!([]));
}

/// SDV for find.files limit.
/// # Brief
/// Search twelve equally ranked files with an explicit limit, the default limit and values outside
/// the contract range.
#[tokio::test]
async fn find_files_limits_results_and_rejects_limits_outside_the_contract_range() {
    let outside = tempfile::tempdir().expect("outside");
    let harness = start(outside.path()).await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let tree = support::directory(&harness, "tree");
    for index in 0..12 {
        file(&tree, &format!("note{index}.txt"));
    }
    let directory = encode(&text(&tree));

    let (_, body) = send(
        &harness,
        &format!("/api/v2/find/file?query=note&limit=2&directory={directory}"),
        None,
    )
    .await;
    assert_eq!(body, json!(["note0.txt", "note1.txt"]));
    // 未指定时默认返回 10 条，同档内按路径排序。
    let (_, body) = send(
        &harness,
        &format!("/api/v2/find/file?query=note&directory={directory}"),
        None,
    )
    .await;
    assert_eq!(body.as_array().expect("array").len(), 10);
    assert_eq!(body[0], "note0.txt");

    for limit in ["201", "0", "-1", "abc", "1.5"] {
        let (status, _) = send(
            &harness,
            &format!("/api/v2/find/file?query=note&limit={limit}&directory={directory}"),
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "limit={limit}");
    }
    // 超出范围的整数由本接口拒绝并说明原因；无法解析为整数的值在参数提取时被拒绝。
    for limit in ["201", "0", "-1"] {
        let (_, body) = send(
            &harness,
            &format!("/api/v2/find/file?query=note&limit={limit}&directory={directory}"),
            None,
        )
        .await;
        assert_eq!(
            body["error"]["error_code"], "workspace.invalid_request",
            "limit={limit}"
        );
        assert_eq!(
            body["error"]["message"], "limit must be between 1 and 200",
            "limit={limit}"
        );
    }
}

/// SDV for find.files search scope.
/// # Brief
/// Search with an explicit directory and confirm that results are relative to it, that the host
/// directory is used when no directory is given, and that unusable directories are rejected.
#[tokio::test]
async fn find_files_searches_only_the_requested_directory() {
    let outside = tempfile::tempdir().expect("outside");
    let startup = directory(outside.path(), "startup");
    let harness = start(&startup).await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let tree = support::directory(&harness, "tree");
    let other = support::directory(&harness, "other");
    file(&tree, "src/note.txt");
    file(&tree, "note.txt");
    file(&startup, "note.txt");
    file(&startup, "other/entry.txt");
    file(&other, "header-note.txt");
    let scoped = tree.join("src");

    let (_, body) = send(
        &harness,
        &format!(
            "/api/v2/find/file?query=note&directory={}",
            encode(&text(&scoped))
        ),
        None,
    )
    .await;
    assert_eq!(
        body,
        json!(["note.txt"]),
        "paths are relative to the requested directory"
    );

    // 未给出 directory 时使用服务启动目录。
    let (status, body) = send(&harness, "/api/v2/find/file?query=note", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body, json!(["note.txt"]));
    // 宿主也可以用请求头指定本次请求的工作目录。
    let (status, body) = send(&harness, "/api/v2/find/file?query=note", Some(&other)).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body, json!(["header-note.txt"]));

    let file_path = tree.join("note.txt");
    let missing = tree.join("missing");
    for (directory, message) in [
        (text(&file_path), "directory must be an existing directory"),
        (text(&missing), "directory must be an existing directory"),
        (
            String::from("src"),
            "directory must be an existing directory",
        ),
    ] {
        let (status, body) = send(
            &harness,
            &format!(
                "/api/v2/find/file?query=note&directory={}",
                encode(&directory)
            ),
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{directory}");
        assert_eq!(body["error"]["message"], message, "{directory}");
    }
}

/// SDV for find.files workspace resolution.
/// # Brief
/// Register a workspace, search it by identifier over the service and HTTP, reject unknown and
/// malformed identifiers, and confirm that an explicit directory takes precedence.
#[tokio::test]
async fn find_files_searches_a_registered_workspace_by_identifier() {
    let outside = tempfile::tempdir().expect("outside");
    let harness = start(outside.path()).await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let registered = support::directory(&harness, "registered");
    let other = support::directory(&harness, "other");
    file(&registered, "note.txt");
    file(&other, "other-note.txt");
    let service = support::service(&harness).await;
    let request = |cwd: PathBuf| WorkspaceCreateRequest {
        cwd: cwd.to_string_lossy().into_owned(),
        additional_roots: None,
        env: None,
        permission_policy: None,
        additional_properties: BTreeMap::new(),
    };
    let registered_directory = registered.clone();
    service
        .call_async(move |service, _| {
            let request = request(registered_directory);
            async move { service.create_workspace(&request).await }
        })
        .await
        .expect("service reachable")
        .expect("workspace registered");

    let (_, body) = send(
        &harness,
        "/api/v2/find/file?query=note&workspace=ws_1",
        None,
    )
    .await;
    assert_eq!(body, json!(["note.txt"]));

    let (status, body) = send(
        &harness,
        "/api/v2/find/file?query=note&workspace=ws_9",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["message"], "workspace not found");
    let (status, body) = send(
        &harness,
        "/api/v2/find/file?query=note&workspace=bogus",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["message"], "invalid workspace id");

    // 同时给出时 directory 优先。
    let (_, body) = send(
        &harness,
        &format!(
            "/api/v2/find/file?query=note&workspace=ws_1&directory={}",
            encode(&text(&other))
        ),
        None,
    )
    .await;
    assert_eq!(body, json!(["other-note.txt"]));

    // 其他插件经服务调用得到相同结果。
    let paths = service
        .call_async(|service, _| async move {
            service
                .find_files(
                    FindRequest {
                        directory: None,
                        workspace: Some(String::from("ws_1")),
                        query: String::from("note"),
                        dirs: Vec::new(),
                        limit: 10,
                        default_directory: PathBuf::new(),
                    },
                    FindCancellation::default(),
                )
                .await
        })
        .await
        .expect("service reachable")
        .expect("workspace searched");
    assert_eq!(paths, ["note.txt"]);
}

/// SDV for find.files filters.
/// # Brief
/// Search with directory filters given as one value and as repeated values, confirm that filters
/// compare whole path segments, and return no paths for the directory result type.
#[tokio::test]
async fn find_files_filters_by_relative_directory_and_rejects_the_directory_type() {
    let outside = tempfile::tempdir().expect("outside");
    let harness = start(outside.path()).await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let tree = support::directory(&harness, "tree");
    for relative in [
        "src/note.txt",
        "src/deep/note.txt",
        "lib/note.txt",
        "src2/note.txt",
        "note.txt",
    ] {
        file(&tree, relative);
    }
    let directory = encode(&text(&tree));
    async fn get(
        harness: &Harness,
        directory: &str,
        filters: &str,
    ) -> (axum::http::StatusCode, Value) {
        send(
            harness,
            &format!("/api/v2/find/file?query=note&directory={directory}{filters}"),
            None,
        )
        .await
    }

    let (_, body) = get(&harness, &directory, "&dirs=src").await;
    assert_eq!(body, json!(["src/note.txt", "src/deep/note.txt"]));
    let (_, body) = get(&harness, &directory, "&dirs=src&dirs=lib").await;
    assert_eq!(
        body,
        json!(["lib/note.txt", "src/note.txt", "src/deep/note.txt"])
    );

    // 重复的 `dirs` 表示数组；值经过解码，尾部的分隔符被忽略。
    let (status, body) = get(&harness, &directory, "&dirs=src%2F&dirs=lib&dirs=src/deep").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!(["lib/note.txt", "src/note.txt", "src/deep/note.txt"])
    );
    // 其他参数重复出现仍然被拒绝。
    let (status, _) = get(&harness, &directory, "&limit=1&limit=2").await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

    // 目录搜索尚未实现：与参考实现一致，返回空结果而不是报错。
    let (status, body) = get(&harness, &directory, "&type=directory").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));
    let (status, body) = get(&harness, &directory, "&type=file").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body.as_array().expect("array").len(), 5);
}

/// SDV for find.files enumeration rules.
/// # Brief
/// Put matching files in hidden, ignored and build directories beside a tracked file, then confirm
/// that only the tracked file is returned.
#[tokio::test]
async fn find_files_skips_hidden_ignored_and_build_directories() {
    let outside = tempfile::tempdir().expect("outside");
    let harness = start(outside.path()).await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let tree = support::directory(&harness, "tree");
    for relative in [
        "note.txt",
        ".hidden/note.txt",
        ".github/note.yml",
        "ignored/note.txt",
        "node_modules/note.js",
        "deep/dist/note.js",
        "build/note.js",
        ".next/note.js",
    ] {
        file(&tree, relative);
    }
    std::fs::write(tree.join(".gitignore"), "ignored/\n").expect("ignore rules");

    let (status, body) = send(
        &harness,
        &format!(
            "/api/v2/find/file?query=note&directory={}",
            encode(&text(&tree))
        ),
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body, json!(["note.txt"]));
}

/// SDV for find.files query constraints.
/// # Brief
/// Send an empty keyword, a keyword that is only whitespace, a request without the keyword and a
/// request with an undeclared parameter.
#[tokio::test]
async fn an_empty_keyword_returns_no_paths_and_unknown_input_is_rejected() {
    let outside = tempfile::tempdir().expect("outside");
    let harness = start(outside.path()).await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let tree = support::directory(&harness, "tree");
    file(&tree, "note.txt");
    file(&tree, "a b.txt");
    let directory = encode(&text(&tree));

    let (status, body) = send(
        &harness,
        &format!("/api/v2/find/file?query=&directory={directory}"),
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    // 空白是普通关键词：只匹配名字里带空格的文件。
    let (_, body) = send(
        &harness,
        &format!("/api/v2/find/file?query=%20&directory={directory}"),
        None,
    )
    .await;
    assert_eq!(body, json!(["a b.txt"]));

    let (status, _) = send(
        &harness,
        &format!("/api/v2/find/file?directory={directory}"),
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &harness,
        &format!("/api/v2/find/file?query=note&directory={directory}&unknown=1"),
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
}

/// SDV for find.files generation ownership.
/// # Brief
/// Search over HTTP, retire the plugin generation, then confirm that the route is gone and that a
/// service reference taken before retirement no longer answers.
#[tokio::test]
async fn find_files_stop_when_the_plugin_generation_retires() {
    let outside = tempfile::tempdir().expect("outside");
    let harness = start(outside.path()).await;
    let activation: Activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let tree = support::directory(&harness, "tree");
    file(&tree, "note.txt");
    let uri = format!(
        "/api/v2/find/file?query=note&directory={}",
        encode(&text(&tree))
    );
    let (status, _) = send(&harness, &uri, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let service = support::service(&harness).await;

    activation
        .deactivate()
        .await
        .expect("workspace plugin retired");

    let (status, _) = send(&harness, &uri, None).await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    // 退役前取得的服务引用随之失效，不能再发起检索。
    let request = FindRequest {
        directory: Some(text(&tree)),
        workspace: None,
        query: String::from("note"),
        dirs: Vec::new(),
        limit: 10,
        default_directory: tree,
    };
    service
        .call_async(move |service, _| {
            let cancellation = FindCancellation::default();
            async move { service.find_files(request, cancellation).await }
        })
        .await
        .expect_err("a retired generation does not search");
}
