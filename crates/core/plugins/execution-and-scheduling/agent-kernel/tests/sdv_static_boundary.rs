//! 静态依赖门禁测试（AC-19，conformance_and_operations.md 3.6/7.5）。
//!
//! 断言 agent-kernel 生产代码只依赖端口契约＋插件 SDK＋基础库，不依赖产品宿主/
//! 具体模型/工具实现/传输/品牌；旁路探针零违规；生产代码无运行期 unwrap/expect/
//! panic。负向控制证明检查器有效（故意构造的禁用样本必须被检出，不代表生产现状）。

#[path = "support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use codeagent_plugin_agent_kernel::MemoryRunStore;
use support::conformance::{self, Scenario};

/// 纯执行内核仅允许框架无关契约及算法基础库；存储适配留在宿主侧。
const ALLOWED_DEPENDENCIES: &[&str] = &[
    "agent-core-spec",
    "chrono",
    "futures-util",
    "serde",
    "serde_json",
    "sha2",
    "tokio",
];

/// 禁止的产品宿主/插件实现依赖前缀。
const FORBIDDEN_DEPENDENCY_PREFIXES: &[&str] = &["codeagent-plugin-"];

/// 禁止的传输/具体模型/工具实现依赖（精确名）。
const FORBIDDEN_DEPENDENCIES: &[&str] = &[
    "core-wire",
    "core-proto",
    "cac-llm",
    "codeagent-plugin-tool-runtime",
    "codeagent-plugin-model-management",
    "model-providers-contracts",
];

/// 禁止的生产源码引用：产品宿主/具体模型/工具/品牌/测试桩。
const FORBIDDEN_SOURCE_PATTERNS: &[(&str, &str)] = &[
    ("codeagent_plugin_", "product host/plugin crate reference"),
    ("LlmRuntimeApi", "concrete model runtime implementation"),
    ("PreparedCall", "concrete model prepared call"),
    ("codeagent.tool.gateway", "host tool gateway service slot"),
    (
        "codeagent.model.provider",
        "host model provider service slot",
    ),
    (
        "codeagent.model.inference",
        "host model inference service slot",
    ),
    ("PRODUCT_BRAND_CANARY", "product brand token"),
    ("MockModelPort", "test stub must not enter production"),
    ("MockToolPort", "test stub must not enter production"),
    ("MockPolicyService", "test stub must not enter production"),
];

/// 检查依赖列表，返回违规（产品宿主/具体实现/传输/品牌/越界）。
fn dependency_violations(deps: &[String]) -> Vec<String> {
    let mut violations = Vec::new();
    for dep in deps {
        if FORBIDDEN_DEPENDENCY_PREFIXES
            .iter()
            .any(|p| dep.starts_with(p))
        {
            violations.push(format!(
                "{dep}: product host/plugin implementation dependency"
            ));
        } else if FORBIDDEN_DEPENDENCIES.contains(&dep.as_str()) {
            violations.push(format!(
                "{dep}: forbidden transport/concrete implementation dependency"
            ));
        } else if !ALLOWED_DEPENDENCIES.contains(&dep.as_str()) {
            violations.push(format!(
                "{dep}: outside the allowed port-contract/SDK/foundational set"
            ));
        }
    }
    violations
}

/// 检查源码文本，返回禁止引用违规。
fn source_violations(source: &str) -> Vec<String> {
    FORBIDDEN_SOURCE_PATTERNS
        .iter()
        .filter(|(pattern, _)| source.contains(pattern))
        .map(|(pattern, why)| format!("{pattern}: {why}"))
        .collect()
}

/// 生产安全扫描：运行期 unwrap/panic 零容忍；expect 仅允许 descriptor.rs 的
/// const 目录查找（编译期求值，非运行期 panic）。
fn safety_violations(source: &str, file_name: &str) -> Vec<String> {
    let mut violations = Vec::new();
    for token in [
        ".unwrap()",
        "panic!",
        "unreachable!",
        "todo!",
        "unimplemented!",
    ] {
        if source.contains(token) {
            violations.push(format!("{file_name}: forbidden runtime {token}"));
        }
    }
    if source.contains(".expect(") {
        let is_const_descriptor = file_name == "descriptor.rs"
            && source.contains("const DESCRIPTOR")
            && source.contains("core_plugin_catalog::find");
        if !is_const_descriptor {
            violations.push(format!(
                "{file_name}: .expect( outside the documented const catalog lookup"
            ));
        }
    }
    violations
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../common/agent-core-kernel")
}

/// 解析 Cargo.toml [dependencies]（生产依赖）名列表。
fn production_dependencies() -> Vec<String> {
    let text = std::fs::read_to_string(manifest_dir().join("Cargo.toml")).expect("read Cargo.toml");
    let mut deps = Vec::new();
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed == "[dependencies]";
            continue;
        }
        if !in_section || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((name, _)) = trimmed.split_once('=') {
            deps.push(
                name.trim()
                    .split('.')
                    .next()
                    .expect("dependency name")
                    .to_string(),
            );
        }
    }
    deps
}

/// 递归收集 src/ 下全部生产 Rust 源文件。
fn production_sources() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&manifest_dir().join("src"), &mut out);
    out.sort();
    out
}

/// AC-19：生产依赖只含端口契约＋SDK＋基础库，无产品宿主/具体模型/工具/传输/品牌。
// covers: AK-F-001
#[test]
fn production_dependencies_only_port_contracts_and_sdk() {
    let deps = production_dependencies();
    assert!(!deps.is_empty(), "must parse production dependencies");
    let violations = dependency_violations(&deps);
    assert!(
        violations.is_empty(),
        "production dependency violations: {violations:?}"
    );
    // 明确断言无产品宿主插件、无传输 wire、无具体模型/工具实现。
    assert!(
        !deps.iter().any(|d| d.starts_with("codeagent-plugin-")),
        "no product host plugin dependency"
    );
    assert!(
        !deps.contains(&"core-wire".to_string()),
        "no transport wire dependency"
    );
    assert!(deps.contains(&"agent-core-spec".to_string()));
    for forbidden in [
        "cordis-plugin-sdk",
        "rusqlite",
        "agent-runtime-contracts",
        "core-contracts",
    ] {
        assert!(
            !deps.iter().any(|dep| dep == forbidden),
            "pure kernel depends on {forbidden}"
        );
    }
}

/// AC-19：生产源码不引用产品宿主/具体模型/工具/品牌/测试桩。
// covers: AK-F-001
#[test]
fn production_source_has_no_host_model_tool_references() {
    let sources = production_sources();
    assert!(!sources.is_empty(), "must collect production sources");
    let mut all = Vec::new();
    for path in &sources {
        let text = std::fs::read_to_string(path).expect("read source");
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
        for v in source_violations(&text) {
            all.push(format!("{name}: {v}"));
        }
    }
    assert!(all.is_empty(), "production source violations: {all:?}");
}

/// AC-19：生产代码无运行期 unwrap/expect/panic（const 目录查找除外）。
// covers: AK-F-001
#[test]
fn production_code_has_no_runtime_panic() {
    let sources = production_sources();
    let mut all = Vec::new();
    for path in &sources {
        let text = std::fs::read_to_string(path).expect("read source");
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string();
        all.extend(safety_violations(&text, &name));
    }
    assert!(all.is_empty(), "production safety violations: {all:?}");
}

/// 负向控制：检查器必须检出故意构造的禁用依赖/品牌词/运行期 panic。
// covers: AK-F-001
#[test]
fn negative_control_samples_are_detected() {
    // 禁用依赖：产品宿主插件、传输 wire、未知越界依赖。
    assert!(!dependency_violations(&["codeagent-plugin-tool-runtime".to_string()]).is_empty());
    assert!(!dependency_violations(&["core-wire".to_string()]).is_empty());
    assert!(!dependency_violations(&["totally-unknown-crate".to_string()]).is_empty());
    // 合规依赖不被误报。
    assert!(
        dependency_violations(&["agent-core-spec".to_string(), "futures-util".to_string()])
            .is_empty()
    );
    for dependency in [
        "cordis-plugin-sdk",
        "rusqlite",
        "core-contracts",
        "agent-runtime-contracts",
    ] {
        assert!(!dependency_violations(&[dependency.to_string()]).is_empty());
    }
    // 禁用源码引用：宿主插件、具体模型、品牌词、测试桩。
    assert!(!source_violations("use codeagent_plugin_model::X;").is_empty());
    assert!(!source_violations("impl LlmRuntimeApi for Foo {}").is_empty());
    assert!(!source_violations(r#"const X: &str = "PRODUCT_BRAND_CANARY";"#).is_empty());
    assert!(!source_violations(r#"let m = MockModelPort::text("x");"#).is_empty());
    assert!(source_violations("use core_contracts::agent_kernel::RunId;").is_empty());
    // 运行期 panic 样本必须被检出；const 目录查找例外不被误报。
    assert!(!safety_violations("fn f() { x.unwrap() }", "foo.rs").is_empty());
    assert!(!safety_violations(r#"fn f() { panic!("x") }"#, "foo.rs").is_empty());
    assert!(!safety_violations(r#"fn f() { x.expect("y") }"#, "foo.rs").is_empty());
    // const 目录查找例外：含 const DESCRIPTOR ＋ core_plugin_catalog::find 的 expect 不误报。
    let const_descriptor = r#"pub const DESCRIPTOR: &str = core_plugin_catalog::find("agent_kernel").expect("built-in");"#;
    assert!(safety_violations(const_descriptor, "descriptor.rs").is_empty());
    // 同名文件但非 const 目录查找的 expect 仍被检出。
    assert!(!safety_violations(r#"fn f() { x.expect("y") }"#, "descriptor.rs").is_empty());
}

/// 旁路探针零违规：黄金脚本在两存储引擎均无绕过提交门/屏障的执行。
// covers: AK-F-001, AK-F-018
#[tokio::test]
async fn bypass_probe_zero_violations_on_golden() {
    for scenario in [
        Scenario::PlainText,
        Scenario::TwoConcurrentTools,
        Scenario::ApprovalRecovery,
    ] {
        let obs = conformance::run_scenario(Arc::new(MemoryRunStore::new()), scenario).await;
        let findings = conformance::probe_bypass(&obs);
        assert!(
            findings.is_zero(),
            "bypass must be zero for {scenario:?}: {findings:?}"
        );
    }
}

/// 测试桩不进入生产依赖图：mock 设施只存在于 tests/，生产源码零引用。
// covers: AK-F-001
#[test]
fn test_stubs_absent_from_production_graph() {
    let deps = production_dependencies();
    assert!(
        !deps
            .iter()
            .any(|d| d.contains("mock") || d.contains("test")),
        "no test/mock crate in production deps"
    );
    for path in production_sources() {
        let text = std::fs::read_to_string(&path).expect("read source");
        assert!(
            !text.contains("MockModelPort")
                && !text.contains("MockToolPort")
                && !text.contains("MockPolicyService"),
            "test stub referenced in production source {}",
            path.display()
        );
    }
}
