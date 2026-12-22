//! 契约冻结候选黄金向量测试（contract_freeze.md 2/3.3/5.2）。
//!
//! 固定输入→固定摘要：对 digest.rs 各域加载 tests/fixtures/digest_vectors.json，
//! 用 Rust 实现重算并与独立 Python 推导的黄金值核对，验证稳定性、域分离与
//! 规范化性质。摘要对齐候选目标信封 {domain,schema_version,payload}
//! （contract_freeze.md 3.3 行163）：组成信封对象→RFC 8785 规范化 JSON→
//! SHA-256。所有向量标注 candidate_pending_freeze：这是对齐设计候选目标，
//! 不声称已冻结（冻结需评审）。本套件不改变公开协议，只锁定当前参考算法。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_agent_kernel::digest;
use serde::Deserialize;

const FIXTURE_JSON: &str = include_str!("fixtures/digest_vectors.json");

#[derive(Deserialize)]
struct Fixture {
    schema_version: u32,
    fixture_id: String,
    vectors: Vec<Vector>,
    pending_domains_without_implementation: Vec<PendingDomain>,
}

#[derive(Deserialize)]
struct Vector {
    domain: String,
    schema_version: u32,
    status: String,
    freeze_state: String,
    digest_algorithm: String,
    input: serde_json::Value,
    canonical_json: String,
    expected_digest_hex: String,
}

#[derive(Deserialize)]
struct PendingDomain {
    domain: String,
    reason: String,
}

fn fixture() -> Fixture {
    serde_json::from_str(FIXTURE_JSON).expect("fixture is valid JSON")
}

/// 独立重组信封 {domain,schema_version,payload}（不经 domain_digest）。
fn envelope(domain: &str, schema_version: u32, payload: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "domain": domain,
        "schema_version": schema_version,
        "payload": payload,
    })
}

/// 每个候选域：Rust domain_digest 重算必须等于独立推导的黄金摘要。
// covers: AK-F-009, AK-F-012
#[test]
fn digest_vectors_match_independent_golden() {
    let f = fixture();
    assert_eq!(f.schema_version, 2);
    assert!(!f.vectors.is_empty());
    for v in &f.vectors {
        let computed =
            digest::domain_digest(&v.domain, v.schema_version, &v.input).expect("domain digest");
        assert_eq!(
            computed.value, v.expected_digest_hex,
            "domain {} digest must match independent golden value",
            v.domain
        );
    }
}

/// 信封规范化 JSON 必须与独立推导一致（排序键、紧凑分隔符、UTF-8）。
// covers: AK-F-009, AK-F-012
#[test]
fn canonical_json_matches_independent_derivation() {
    let f = fixture();
    for v in &f.vectors {
        let canon = digest::canonical_json(&envelope(&v.domain, v.schema_version, &v.input))
            .expect("canonical json");
        assert_eq!(
            canon, v.canonical_json,
            "domain {} envelope canonical JSON must match",
            v.domain
        );
    }
}

/// 独立交叉核验：用公开 sha256_hex＋canonical_json 重组成信封
/// {domain,schema_version,payload} 并直接哈希规范化字节，不调用 domain_digest，
/// 验证其组合逻辑与黄金值一致。
// covers: AK-F-009, AK-F-012
#[test]
fn independent_envelope_composition_cross_check() {
    let f = fixture();
    for v in &f.vectors {
        let canon = digest::canonical_json(&envelope(&v.domain, v.schema_version, &v.input))
            .expect("canonical json");
        let independent = digest::sha256_hex(canon.as_bytes());
        assert_eq!(
            independent, v.expected_digest_hex,
            "domain {} envelope composition",
            v.domain
        );
    }
}

/// 黄金向量稳定：同一输入多次重算摘要不变（确定性）。
// covers: AK-F-009, AK-F-012
#[test]
fn digest_vectors_stable_across_recomputation() {
    let f = fixture();
    for v in &f.vectors {
        let first = digest::domain_digest(&v.domain, v.schema_version, &v.input).expect("digest");
        let second = digest::domain_digest(&v.domain, v.schema_version, &v.input).expect("digest");
        assert_eq!(
            first.value, second.value,
            "domain {} must be deterministic",
            v.domain
        );
        assert_eq!(first.value, v.expected_digest_hex);
    }
}

/// 域分离：同一 payload 在不同域摘要不同，禁止跨域比较。
// covers: AK-F-009, AK-F-012
#[test]
fn domain_separation_holds() {
    let payload = serde_json::json!({"call_id": "call-a", "x": 1});
    let a = digest::domain_digest("agent_kernel.tool_args.v1", 1, &payload).expect("digest a");
    let b = digest::domain_digest("agent_kernel.tool_binding.v1", 1, &payload).expect("digest b");
    assert_ne!(
        a.value, b.value,
        "different domains must yield different digests"
    );
    // 同域同 payload 同 schema_version 必相同。
    let a2 = digest::domain_digest("agent_kernel.tool_args.v1", 1, &payload).expect("digest a2");
    assert_eq!(a.value, a2.value);
}

/// schema_version 绑定进信封：同域同 payload 不同 schema_version 摘要不同。
// covers: AK-F-009, AK-F-012
#[test]
fn schema_version_is_bound_into_envelope() {
    let payload = serde_json::json!({"call_id": "call-a", "x": 1});
    let v1 = digest::domain_digest("agent_kernel.tool_args.v1", 1, &payload).expect("digest v1");
    let v2 = digest::domain_digest("agent_kernel.tool_args.v1", 2, &payload).expect("digest v2");
    assert_ne!(v1.value, v2.value, "schema_version must change the digest");
}

/// 信封字段来自参数而非 payload：payload 内伪造 domain/schema_version 键
/// 不能冒充其他域或其他版本的摘要。
// covers: AK-F-009, AK-F-012
#[test]
fn payload_cannot_spoof_envelope_fields() {
    let spoof = serde_json::json!({
        "domain": "agent_kernel.tool_binding.v1",
        "schema_version": 7,
        "x": 1,
    });
    let honest = serde_json::json!({"x": 1});
    let args = digest::domain_digest("agent_kernel.tool_args.v1", 1, &spoof).expect("args digest");
    let binding =
        digest::domain_digest("agent_kernel.tool_binding.v1", 7, &honest).expect("binding digest");
    assert_ne!(
        args.value, binding.value,
        "payload keys must not impersonate the envelope"
    );
    // 伪造键只是普通 payload 内容：与去掉伪造键的同域摘要也不同。
    let plain = digest::domain_digest("agent_kernel.tool_args.v1", 1, &honest).expect("plain");
    assert_ne!(args.value, plain.value);
}

/// 规范化性质：对象键排序、紧凑分隔符；键序不同的等价对象摘要相同。
// covers: AK-F-009, AK-F-012
#[test]
fn canonical_json_sorts_keys_and_is_compact() {
    let ordered = serde_json::json!({"a": 1, "b": 2, "c": 3});
    let shuffled = serde_json::json!({"c": 3, "b": 2, "a": 1});
    let canon = digest::canonical_json(&ordered).expect("canonical");
    assert_eq!(canon, r#"{"a":1,"b":2,"c":3}"#);
    let d1 = digest::domain_digest("agent_kernel.tool_args.v1", 1, &ordered).expect("d1");
    let d2 = digest::domain_digest("agent_kernel.tool_args.v1", 1, &shuffled).expect("d2");
    assert_eq!(d1.value, d2.value, "key order must not affect digest");
}

/// 所有向量标注候选域待冻结；覆盖任务点名域与契约候选域。
#[test]
fn candidate_domains_marked_pending_freeze() {
    let f = fixture();
    for v in &f.vectors {
        assert_eq!(
            v.freeze_state, "candidate_pending_freeze",
            "domain {} must be marked candidate",
            v.domain
        );
        assert_eq!(v.digest_algorithm, "sha256_rfc8785");
        assert!(
            v.schema_version >= 1,
            "domain {} envelope schema_version must be nonzero",
            v.domain
        );
        assert!(["production", "test_facility", "contract_candidate"].contains(&v.status.as_str()));
    }
    let domains: Vec<&str> = f.vectors.iter().map(|v| v.domain.as_str()).collect();
    for required in [
        "agent_kernel.model_request.v1",
        "agent_kernel.tool_args.v1",
        "agent_kernel.tool_binding.v1",
        "agent_kernel.tool_receipt.v1",
        "agent_kernel.run_binding.v1",
        "agent_kernel.tool_outcome.v1",
        "agent_kernel.fact_payload.v1",
        "agent_kernel.public_event.v1",
    ] {
        assert!(
            domains.contains(&required),
            "missing required domain vector {required}"
        );
    }
    assert!(
        f.vectors.len() >= 20,
        "expected comprehensive domain coverage"
    );
}

/// 尚无生产实现的候选域（host_turn/prompt 等）登记为待裁决，不伪造向量。
#[test]
fn pending_domains_documented_without_fabrication() {
    let f = fixture();
    assert!(!f.pending_domains_without_implementation.is_empty());
    for p in &f.pending_domains_without_implementation {
        assert!(!p.domain.is_empty());
        assert!(!p.reason.is_empty());
        // 待裁决域不得出现在已生成向量中（不伪造摘要）。
        assert!(
            !f.vectors.iter().any(|v| v.domain == p.domain),
            "pending domain must not have a fabricated vector"
        );
    }
    let _ = f.fixture_id;
}

/// 生产摘要助手与通用域摘要一致：run_binding/tool_outcome/fact_payload 助手
/// 等于对 DTO 投影调用 domain_digest（链接助手与黄金向量域）。
// covers: AK-F-009, AK-F-012
#[test]
fn production_helpers_align_with_domain_digest() {
    let binding = support::binding();
    let projection = serde_json::to_value(&binding).expect("binding projection");
    let helper = digest::run_binding_digest(&binding).expect("run_binding_digest");
    // RunBinding 自带 schema_version：信封用 DTO 自身值。
    let generic = digest::domain_digest(
        digest::RUN_BINDING_DOMAIN,
        binding.schema_version,
        &projection,
    )
    .expect("domain_digest");
    assert_eq!(
        helper.value, generic.value,
        "run_binding helper must equal generic domain digest"
    );

    let outcome = core_contracts::agent_kernel::ToolOutcome::Succeeded(
        core_contracts::agent_kernel::ToolResultData {
            content: serde_json::json!({"ok": true}),
        },
    );
    let outcome_projection = serde_json::to_value(&outcome).expect("outcome projection");
    let helper = digest::tool_outcome_digest(&outcome).expect("tool_outcome_digest");
    // ToolOutcome 无 schema_version：信封用候选默认 1（文档标注，待冻结）。
    let generic = digest::domain_digest(
        digest::TOOL_OUTCOME_DOMAIN,
        digest::CANDIDATE_SCHEMA_VERSION,
        &outcome_projection,
    )
    .expect("domain_digest");
    assert_eq!(
        helper.value, generic.value,
        "tool_outcome helper must equal generic domain digest"
    );
}
