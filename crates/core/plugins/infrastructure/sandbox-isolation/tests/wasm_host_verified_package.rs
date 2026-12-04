//! 在 WASM 加载边界使用真实签名包验证身份、能力和资源上限。

use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::{
    CapabilityDecl, HostCompatibility, PluginManifest, TrustedKeyRing, VerifiedPluginPackage,
    verify_zip_package, zip_signing_payload,
};
use codeagent_plugin_sandbox_isolation::wasm_host::{
    HostError, ResourceKind, WasmHost, WasmLimits,
};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Write},
    time::{Duration, Instant},
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[path = "wasm_host_verified_package/health.rs"]
mod health;
#[path = "wasm_host_verified_package/wasi.rs"]
mod wasi;

const ABI: &str = r#"
    (memory (export "memory") 1)
    (func (export "codeagent-alloc-v1") (param i32) (result i32) i32.const 0)
    (func (export "codeagent-invoke-v1") (param i32 i32) (result i32 i32)
        local.get 0 local.get 1)
"#;

fn signed_package(
    runtime: &str,
    additional_wat: &str,
    memory_bytes: u64,
    fuel: u64,
) -> VerifiedPluginPackage {
    signed_package_with_comment(runtime, additional_wat, memory_bytes, fuel, "")
}

fn signed_package_with_comment(
    runtime: &str,
    additional_wat: &str,
    memory_bytes: u64,
    fuel: u64,
    comment: &str,
) -> VerifiedPluginPackage {
    signed_artifact(
        wat::parse_str(format!("(module {additional_wat} {ABI})")).unwrap(),
        runtime,
        "codeagent.v1.wasm",
        "",
        memory_bytes,
        fuel,
        comment,
    )
}

fn signed_artifact(
    artifact: Vec<u8>,
    runtime: &str,
    protocol: &str,
    permissions: &str,
    memory_bytes: u64,
    fuel: u64,
    comment: &str,
) -> VerifiedPluginPackage {
    let name = if runtime == "wasm" {
        "plugin.wasm"
    } else {
        "worker.exe"
    };
    let digest = hex::encode(Sha256::digest(&artifact));
    let manifest = format!(
        r#"manifest_version: 1
plugin_id: example.echo
plugin_version: 1.0.0
publisher_id: test
key_id: test-signing-key
runtime_kind: {runtime}
target_platforms: [test-platform]
host_api_range: ">=1.0.0 <2.0.0"
protocol_version: {protocol}
capabilities:
  - capability_type: tool
    name: ExampleEcho
    service_version: 1
{permissions}
config_schema: config.json
state_schema: state.json
replace_policy: fixed
state_migration: none
health_policy:
  window_seconds: 300
  error_rate_percent: 5
  p95_baseline_multiplier: 2
  cooldown_seconds: 60
resources:
  memory_bytes: {memory_bytes}
  fuel: {fuel}
  concurrency: 1
  deadline_seconds: 1
artifact_sha256: {digest}
"#
    );
    let checksums = format!(r#"{{"{name}":"{digest}"}}"#);
    let key = SigningKey::from_bytes(&[3; 32]);
    let signature = key.sign(
        &zip_signing_payload(
            &PluginManifest::from_yaml(&manifest).unwrap(),
            checksums.as_bytes(),
        )
        .unwrap(),
    );
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    archive.set_comment(comment).unwrap();
    for (path, contents) in [
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", checksums.as_bytes()),
        ("signature.sig", signature.to_bytes().as_slice()),
        (name, artifact.as_slice()),
    ] {
        archive
            .start_file(path, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(contents).unwrap();
    }
    let bytes = archive.finish().unwrap().into_inner();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert("test-signing-key", key.verifying_key().to_bytes())
        .unwrap();
    verify_zip_package(&bytes, &trust).unwrap()
}

fn capability() -> CapabilityDecl {
    CapabilityDecl {
        capability_type: "tool".into(),
        name: "ExampleEcho".into(),
        service_version: 1,
    }
}

fn compatibility() -> HostCompatibility {
    HostCompatibility::new("1.0.0", "test-platform", "codeagent.v1.wasm").unwrap()
}

#[test]
fn binds_the_verified_artifact_to_one_exact_capability() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let package = signed_package("wasm", "", 65_536, 1_000);
    let capability = capability();
    let loaded = host
        .load_verified_package(&package, &compatibility(), &capability)
        .unwrap();
    assert_eq!(loaded.capability(), &capability);
    assert_eq!(loaded.identity().plugin_id, "example.echo");
    assert_eq!(loaded.identity().version, "1.0.0");
    assert_eq!(loaded.invoke(&[0, 255, 1]).unwrap(), [0, 255, 1]);
    for wrong in [
        CapabilityDecl {
            service_version: 2,
            ..capability.clone()
        },
        CapabilityDecl {
            capability_type: "memory".into(),
            ..capability.clone()
        },
        CapabilityDecl {
            name: "Other".into(),
            ..capability
        },
    ] {
        assert!(matches!(
            host.load_verified_package(&package, &compatibility(), &wrong),
            Err(HostError::PackageCapabilityMismatch)
        ));
    }
}

#[test]
fn rejects_worker_artifacts_incompatible_hosts_and_all_imports() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let worker = signed_package("worker", "", 65_536, 1_000);
    assert!(matches!(
        host.load_verified_package(&worker, &compatibility(), &capability()),
        Err(HostError::PackageRuntimeMismatch)
    ));
    let wasm = signed_package("wasm", "", 65_536, 1_000);
    let wrong_host = HostCompatibility::new("2.0.0", "test-platform", "codeagent.v1.wasm").unwrap();
    assert!(matches!(
        host.load_verified_package(&wasm, &wrong_host, &capability()),
        Err(HostError::PackageIncompatible(_))
    ));
    let wasm = signed_package("wasm", r#"(import "wasi" "open" (func))"#, 65_536, 1_000);
    assert!(matches!(
        host.load_verified_package(&wasm, &compatibility(), &capability()),
        Err(HostError::ImportsDenied)
    ));
}

#[test]
fn clamps_invocations_to_both_signed_manifest_and_host_budgets() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let limited = signed_package("wasm", "", 32_768, 1_000);
    let plugin = host
        .load_verified_package(&limited, &compatibility(), &capability())
        .unwrap();
    assert!(matches!(
        plugin.invoke(b"valid"),
        Err(HostError::ResourceExhausted(ResourceKind::Memory))
    ));
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let limited = signed_package("wasm", "", 65_536, 1);
    let plugin = host
        .load_verified_package(&limited, &compatibility(), &capability())
        .unwrap();
    assert!(matches!(
        plugin.invoke(b"valid"),
        Err(HostError::ResourceExhausted(ResourceKind::Fuel))
    ));
    let host = WasmHost::new(WasmLimits {
        max_memory_bytes: 32_768,
        ..WasmLimits::default()
    })
    .unwrap();
    let permissive = signed_package("wasm", "", 262_144, 1_000);
    let plugin = host
        .load_verified_package(&permissive, &compatibility(), &capability())
        .unwrap();
    assert!(matches!(
        plugin.invoke(b"valid"),
        Err(HostError::ResourceExhausted(ResourceKind::Memory))
    ));
}

#[test]
fn version_digest_binding_survives_dropping_the_last_plugin_handle() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let package = signed_package("wasm", "", 65_536, 1_000);
    let active = host
        .load_verified_package(&package, &compatibility(), &capability())
        .unwrap();
    let changed = signed_package("wasm", "", 65_536, 2_000);
    assert!(matches!(
        host.load_verified_package(&changed, &compatibility(), &capability()),
        Err(HostError::PackageVersionConflict)
    ));
    drop(active);
    assert!(matches!(
        host.load_verified_package(&changed, &compatibility(), &capability()),
        Err(HostError::PackageVersionConflict)
    ));
    let reloaded = host
        .load_verified_package(&package, &compatibility(), &capability())
        .unwrap();
    assert_eq!(reloaded.invoke(b"original").unwrap(), b"original");
}

#[test]
fn the_same_manifest_in_a_different_zip_does_not_match_the_package_binding() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let original = signed_package("wasm", "", 65_536, 1_000);
    let repacked = signed_package_with_comment("wasm", "", 65_536, 1_000, "repacked");
    assert_eq!(original.manifest_sha256(), repacked.manifest_sha256());
    assert_eq!(original.artifact(), repacked.artifact());
    assert_ne!(original.package_sha256(), repacked.package_sha256());
    let _active = host
        .load_verified_package(&original, &compatibility(), &capability())
        .unwrap();
    assert!(matches!(
        host.load_verified_package(&repacked, &compatibility(), &capability()),
        Err(HostError::PackageVersionConflict)
    ));
}

#[test]
fn signed_deadline_covers_guest_initialization() {
    let host = WasmHost::new(WasmLimits {
        fuel: u64::MAX,
        invocation_timeout: Duration::from_secs(10),
        ..WasmLimits::default()
    })
    .unwrap();
    let package = signed_package(
        "wasm",
        "(func $init (loop $spin br $spin)) (start $init)",
        65_536,
        u64::MAX,
    );
    let plugin = host
        .load_verified_package(&package, &compatibility(), &capability())
        .unwrap();
    let start = Instant::now();
    assert!(matches!(
        plugin.invoke(b"valid"),
        Err(HostError::ResourceExhausted(ResourceKind::Deadline))
    ));
    assert!(start.elapsed() < Duration::from_secs(8));
}

#[test]
fn both_loaders_reject_a_forwarding_view_with_replaced_unsigned_artifact_bytes() {
    use plugin_framework_contracts::plugin_management::{PackageView, VerifiedPlugin};
    struct Replaced(VerifiedPluginPackage);
    impl PackageView for Replaced {
        fn plugin(&self) -> &VerifiedPlugin {
            self.0.plugin()
        }
        fn artifact(&self) -> (&str, &[u8]) {
            ("plugin.wasm", b"unsigned replacement")
        }
        fn files(&self) -> Box<dyn Iterator<Item = (&str, &[u8])> + '_> {
            Box::new(self.0.files())
        }
        fn manifest_sha256(&self) -> &str {
            self.0.manifest_sha256()
        }
        fn package_sha256(&self) -> &str {
            self.0.package_sha256()
        }
        fn signature_sha256(&self) -> &str {
            self.0.signature_sha256()
        }
    }
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let replaced = Replaced(signed_package("wasm", "", 65_536, 1_000));
    assert!(matches!(
        host.load_verified_package(&replaced, &compatibility(), &capability()),
        Err(HostError::UnverifiedPackage)
    ));
    assert!(matches!(
        host.load_verified_component(
            &replaced,
            &compatibility(),
            &capability(),
            codeagent_plugin_sandbox_isolation::wasm_host::WasiProfile::EmptyEnvironment
        ),
        Err(HostError::UnverifiedPackage)
    ));
}
