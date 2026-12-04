//! 单元与本机集成测试共享的已签名 WASI 组件夹具。

use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::{PluginManifest, zip_signing_payload};
use ed25519_dalek::{Signer, SigningKey};
use external_wire::worker::InvokeResponse;
use prost::Message;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

pub(crate) fn signed_configured_wasi_fixture(
    plugin_id: &str,
    version: &str,
    capability_type: &str,
    capabilities: &[&str],
    reply: &str,
    policy: &str,
    (guest_prefix, conflicts, extra_manifest): (&str, &[&str], &str),
) -> Vec<u8> {
    let response = InvokeResponse {
        status: "completed".into(),
        output: reply.as_bytes().to_vec(),
        side_effect_state: "None".into(),
        ..Default::default()
    }
    .encode_to_vec();
    let bytes = response
        .iter()
        .map(|byte| format!("\\{byte:02x}"))
        .collect::<String>();
    let size = response.len();
    // 测试组件从真实请求复制 request_id，再追加正确的 Worker 结果字段。
    let artifact = wat::parse_str(format!(
        r#"
        (component
          (import "wasi:cli/environment@0.2.0" (instance $environment
            (export "get-environment" (func (result (list (tuple string string)))))))
          (alias export $environment "get-environment" (func $get-environment))
          (core module $memory-module
            (memory (export "memory") 1)
            (data (i32.const 16) "{bytes}")
            (func (export "allocate") (param i32 i32 i32 i32) (result i32) i32.const 1024))
          (core instance $memory-instance (instantiate $memory-module))
          (alias core export $memory-instance "memory" (core memory $memory))
          (alias core export $memory-instance "allocate" (core func $allocate))
          (core func $environment-call
            (canon lower (func $get-environment) (memory $memory) (realloc $allocate)))
          (core module $guest
            (import "host" "memory" (memory 1))
            (import "host" "get-environment" (func $read-environment (param i32)))
            (func (export "invoke") (param $input i32) (param i32) (result i32) (local $prefix i32)
              {guest_prefix}
              i32.const 0 call $read-environment i32.const 4 i32.load if unreachable end
              local.get $input i32.load8_u i32.const 10 i32.ne if unreachable end
              local.get $input i32.load8_u offset=1
              i32.const 2 i32.add local.set $prefix
              i32.const 4096 local.get $input local.get $prefix memory.copy
              i32.const 4096 local.get $prefix i32.add i32.const 16 i32.const {size} memory.copy
              i32.const 8 i32.const 4096 i32.store
              i32.const 12 local.get $prefix i32.const {size} i32.add i32.store
              i32.const 8))
          (core instance $instance (instantiate $guest (with "host" (instance
            (export "memory" (memory $memory))
            (export "get-environment" (func $environment-call))))))
          (alias core export $instance "invoke" (core func $invoke))
          (func (export "codeagent-invoke-v1") (param "input" (list u8)) (result (list u8))
            (canon lift (core func $invoke) (memory $memory) (realloc $allocate))))
    "#
    ))
    .unwrap();
    let digest = hex::encode(Sha256::digest(&artifact));
    let conflicts = serde_json::to_string(conflicts).unwrap();
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let capabilities = capabilities
        .iter()
        .map(|name| {
            format!(
                "  - capability_type: {capability_type}\n    name: {name}\n    service_version: 1\n"
            )
        })
        .collect::<String>();
    let manifest = format!(
        r#"
manifest_version: 1
plugin_id: {plugin_id}
plugin_version: {version}
publisher_id: fixture
key_id: fixture
runtime_kind: wasm
target_platforms: [{platform}]
host_api_range: ">=1.0.0 <2.0.0"
protocol_version: codeagent.v1.worker
capabilities:
{capabilities}
config_schema: config.json
state_schema: state.json
replace_policy: {policy}
conflicts: {conflicts}
state_migration: none
health_policy:
  window_seconds: 300
  error_rate_percent: 5
  p95_baseline_multiplier: 2
  cooldown_seconds: 60
resources:
  memory_bytes: 65536
  fuel: 100000
  concurrency: 1
  deadline_seconds: 10
artifact_sha256: {digest}
{extra_manifest}
    "#
    );
    let checksums = format!(r#"{{"plugin.wasm":"{digest}"}}"#);
    let signature = SigningKey::from_bytes(&[0x23; 32])
        .sign(
            &zip_signing_payload(
                &PluginManifest::from_yaml(&manifest).unwrap(),
                checksums.as_bytes(),
            )
            .unwrap(),
        )
        .to_bytes();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", checksums.as_bytes()),
        ("signature.sig", signature.as_slice()),
        ("plugin.wasm", artifact.as_slice()),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
