//! 负向断言：业务插件零 SSE 引用、零总线服务槽解析。

use std::{fs, path::PathBuf};

const FORBIDDEN: [&str; 3] = ["SseEventBusService", "EventAppendInput", "SessionFactEvent"];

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
                if name == "target" || name == "sdk-integration" {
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
        "业务插件不得引用 SSE 契约（翻译职责归总线，接线职责归组合根）：\n{}",
        violations.join("\n")
    );
}
