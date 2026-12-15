//! 跨实现信封一致性（contract_freeze.md 3.3 行163 候选目标，ports.md 5.1）。
//!
//! agent-kernel／cac-llm／tool-runtime 三个公开 domain_digest 实现必须对同一
//! {domain,schema_version,payload} 信封产生相同摘要，并等于用公开
//! canonical_json＋sha256_hex 独立重组信封的结果。授权适配的私有实现经其
//! sdv_kernel_policy 的 grant identity／镜像摘要可观测值核对。
//! 原始字节摘要仍为精确字节序列的 SHA-256（行164）。
//! candidate_pending_freeze：对齐设计候选目标，不声称已冻结（冻结需评审）。

use codeagent_plugin_agent_kernel::digest as kernel_digest;
use codeagent_plugin_cac_llm::model_port::digest as model_digest;
use codeagent_plugin_tool_runtime::kernel_tool_port::digest as tool_digest;
use core_contracts::agent_kernel::DigestAlgorithm;
use serde_json::json;

/// 独立重组信封：canonical_json({domain,schema_version,payload}) → sha256_hex。
fn independent_envelope_digest(
    domain: &str,
    schema_version: u32,
    payload: &serde_json::Value,
) -> String {
    let envelope = json!({
        "domain": domain,
        "schema_version": schema_version,
        "payload": payload,
    });
    let canonical = kernel_digest::canonical_json(&envelope).expect("canonical json");
    kernel_digest::sha256_hex(canonical.as_bytes())
}

/// 三个公开实现对同一信封逐字节一致，且等于独立重组值。
#[test]
fn public_implementations_agree_on_envelope() {
    let cases = [
        (
            "agent_kernel.tool_args.v1",
            1u32,
            json!({"x": 1, "nested": {"a": [1, 2, 3]}, "flag": true}),
        ),
        (
            "agent_kernel.model_request.v1",
            1,
            json!({"messages": [{"role": "user", "content": "hi"}], "model": {"model_id": "model-a"}}),
        ),
        (
            "agent_kernel.run_binding.v1",
            1,
            json!({"schema_version": 1, "subject": {"subject_kind": "user", "subject_id": "s1"}}),
        ),
        (
            "agent_kernel.public_event.v1",
            1,
            json!({"event_type": "agent_kernel.run_terminal", "object_key": "turn:t1"}),
        ),
        (
            "agent_kernel.tool_receipt.v1",
            2,
            json!({"call_id": "c1", "outcome": {"succeeded": {"content": {"ok": true}}}}),
        ),
        ("agent_kernel.host.config.v1", 1, json!("demo-config")),
    ];
    for (domain, schema_version, payload) in cases {
        let kernel =
            kernel_digest::domain_digest(domain, schema_version, &payload).expect("kernel digest");
        let model =
            model_digest::domain_digest(domain, schema_version, &payload).expect("model digest");
        let tool =
            tool_digest::domain_digest(domain, schema_version, &payload).expect("tool digest");
        assert_eq!(
            kernel.value, model.value,
            "cac-llm must match agent-kernel for {domain}"
        );
        assert_eq!(
            kernel.value, tool.value,
            "tool-runtime must match agent-kernel for {domain}"
        );
        assert_eq!(kernel.algorithm, DigestAlgorithm::Sha256Rfc8785);
        assert_eq!(model.algorithm, DigestAlgorithm::Sha256Rfc8785);
        assert_eq!(tool.algorithm, DigestAlgorithm::Sha256Rfc8785);
        assert_eq!(
            kernel.value,
            independent_envelope_digest(domain, schema_version, &payload),
            "envelope composition must match independent recomposition for {domain}"
        );
    }
}

/// 域分离与 schema_version 绑定跨实现成立：不同域／不同版本禁止相等。
#[test]
fn domain_and_schema_version_separation_across_implementations() {
    let payload = json!({"x": 1});
    let args =
        kernel_digest::domain_digest("agent_kernel.tool_args.v1", 1, &payload).expect("args");
    let binding =
        tool_digest::domain_digest("agent_kernel.tool_binding.v1", 1, &payload).expect("binding");
    assert_ne!(
        args.value, binding.value,
        "different domains must differ across implementations"
    );
    let v2 = model_digest::domain_digest("agent_kernel.tool_args.v1", 2, &payload).expect("v2");
    assert_ne!(
        args.value, v2.value,
        "schema_version must bind into the envelope"
    );
}

/// 原始字节摘要保持精确字节 SHA-256，不做字符转码（contract_freeze.md 3.3 行164）。
#[test]
fn raw_bytes_digest_stays_exact_sha256() {
    let bytes = b"\x00\x01{\"a\":1}\xff";
    let raw = model_digest::raw_bytes_digest(bytes).expect("raw digest");
    assert_eq!(raw.algorithm, DigestAlgorithm::Sha256);
    assert_eq!(raw.value, kernel_digest::sha256_hex(bytes));
}
