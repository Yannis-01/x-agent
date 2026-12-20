//! 负向断言：业务插件生产代码零 SSE 引用、零总线服务槽解析。

use std::{fs, path::PathBuf};

const FORBIDDEN: [&str; 8] = [
    "SseEventBusService",
    "EventAppendInput",
    "SessionFactEvent",
    // 已退役的旁路符号：防止第六代入口回流。
    "SsePublicationBus",
    "RuntimePublicEvents",
    // 已删除的旧投影路径符号：Notification 投影与直写口不允许回流。
    "NotificationScope",
    "publish_catalog_updated",
    "EventJournal::append",
];

#[test]
fn business_plugins_never_reference_sse_contracts() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../");
    let mut violations = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.is_dir() {
                // 集成测试会注入宿主投影替身；生产代码的依赖边界不限制这些验证夹具。
                if name == "target" || name == "sdk-integration" || name == "tests" {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !name.ends_with(".rs") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            for needle in FORBIDDEN {
                if text.contains(needle) {
                    violations.push(format!("{} references {}", path.display(), needle));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "业务插件通过作用域端口发布，领域翻译和接线归宿主组合层：\n{}",
        violations.join("\n")
    );
}

#[test]
fn sse_transport_never_reads_business_sql_or_creates_business_scopes() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../..");
    let mut paths = vec![workspace.join("crates/core/bootstrap-runtime/src/events/sse_bus.rs")];
    let transport = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/plugin/sse_event_bus");
    paths.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/plugin/sse_event_bus.rs"));
    paths.extend(
        fs::read_dir(transport)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "rs")),
    );
    for path in paths {
        let text = fs::read_to_string(&path).unwrap();
        for forbidden in [
            "SqliteStore",
            "rusqlite",
            "SseEventSource",
            "session_directory",
            "directory_session_count",
            "new_event_namespace",
            "create_room",
            "EventScopeBinding::new",
        ] {
            assert!(
                !text.contains(forbidden),
                "{} contains {forbidden}",
                path.display()
            );
        }
    }
}
