//! Worker Memory 仅绑定精确签名身份和无权限的一元排序能力。

use codeagent_plugin_extension_management::PluginManifestExt as _;
use super::*;

#[test]
fn memory_binding_accepts_only_exact_allowlisted_stateless_rank_capability() {
    let pin = format!("fixture.rank@1.0.0#{}", "7a".repeat(32));
    let binding = WorkerBinding::parse_memory(&pin).unwrap();
    assert!(binding.is_memory());
    assert!(binding.operation().is_none());
    assert!(!binding.streaming && !binding.requires_hydration());
    assert_eq!(binding.pin().package_sha256, "7a".repeat(32));
    assert!(WorkerBinding::parse_memory("fixture.rank@1.0.0").is_err());
    assert!(WorkerBinding::parse_memory(&format!("memory.rank={pin}")).is_err());

    let mut manifest = PluginManifest::from_yaml(r#"
manifest_version: 1
plugin_id: fixture.rank
plugin_version: 1.0.0
publisher_id: fixture
key_id: fixture
runtime_kind: worker
target_platforms: [windows-x86_64]
host_api_range: '^1'
protocol_version: codeagent.v1.worker
capabilities: [{capability_type: memory, name: memory.rank, service_version: 1}]
config_schema: config.json
state_schema: state.json
replace_policy: allowlisted
state_migration: none
health_policy: {window_seconds: 300, error_rate_percent: 5, p95_baseline_multiplier: 2, cooldown_seconds: 60}
resources: {memory_bytes: 134217728, fuel: 1000, concurrency: 1, deadline_seconds: 1}
artifact_sha256: '0000000000000000000000000000000000000000000000000000000000000000'
"#).unwrap();
    assert!(binding.accepts(&manifest));
    manifest.capabilities[0].service_version = 2;
    assert!(!binding.accepts(&manifest));
    manifest.capabilities[0].service_version = 1;
    manifest.capabilities[0].name = "memory.search".into();
    assert!(!binding.accepts(&manifest));
    manifest.capabilities[0].name = "memory.rank".into();
    manifest.replace_policy = ReplacePolicy::Fixed;
    assert!(!binding.accepts(&manifest));
    manifest.replace_policy = ReplacePolicy::Allowlisted;
    manifest.state_migration = StateMigration::Required;
    assert!(!binding.accepts(&manifest));
    manifest.state_migration = StateMigration::None;
    manifest.permissions.process_spawn = true;
    assert!(!binding.accepts(&manifest));
}
