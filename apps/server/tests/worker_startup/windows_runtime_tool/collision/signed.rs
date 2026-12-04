//! 使用真实签名工件验证 Worker 与 WASI 的跨运行时装配门禁。

use codeagent_plugin_extension_management::PluginManifestExt as _;
use super::*;

#[tokio::test]
async fn signed_wasi_manifest_blocks_worker_in_either_assembly_order() {
    let data = tempfile::tempdir().unwrap();
    let (digest, trust) = install(data.path(), "1.0.0");
    install_conflicting_wasi(data.path(), &trust);
    for worker_first in [true, false] {
        let profile = Profile::default();
        let worker =
            WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{digest}"))
                .unwrap();
        let wasi = WasiTextBinding::parse("count_characters=fixture.wasi@1.0.0").unwrap();
        let opened = LocalService::open_with_runtime(
            data.path(),
            "127.0.0.1:0".parse().unwrap(),
            LAUNCHER,
            &profile,
            trust.clone(),
            async |service| {
                if worker_first {
                    service.attach_installed_worker(worker, &profile).await?;
                    service.configure_wasi(&[wasi], None).await
                } else {
                    service.configure_wasi(&[wasi], None).await?;
                    service
                        .attach_installed_online_worker(worker, &profile)
                        .await
                }
            },
            |_| panic!("签名包冲突不得发布服务就绪"),
        )
        .await;
        let error = opened
            .err()
            .expect("one-sided signed manifest conflict must abort startup");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(
            error
                .to_string()
                .contains("signed plugin composition conflicts"),
            "{error}"
        );
    }
}

fn install_conflicting_wasi(root: &Path, trust: &TrustedKeyRing) {
    // 返回带原请求 ID 的成功信封，工件也可用于合成健康探测。
    let artifact = wat::parse_str(
        r#"
        (component
          (core module $m
            (memory (export "memory") 1)
            (data (i32.const 16) "\12\09completed\32\04None")
            (func (export "alloc") (param i32 i32 i32 i32) (result i32) i32.const 1024)
            (func (export "invoke") (param $p i32) (param i32) (result i32) (local $n i32)
              local.get $p i32.load8_u offset=1 i32.const 2 i32.add local.set $n
              i32.const 4096 local.get $p local.get $n memory.copy
              i32.const 4096 local.get $n i32.add i32.const 16 i32.const 17 memory.copy
              i32.const 0 i32.const 4096 i32.store
              i32.const 4 local.get $n i32.const 17 i32.add i32.store
              i32.const 0))
          (core instance $i (instantiate $m))
          (alias core export $i "memory" (core memory $memory))
          (alias core export $i "alloc" (core func $alloc))
          (alias core export $i "invoke" (core func $invoke))
          (func (export "codeagent-invoke-v1") (param "input" (list u8)) (result (list u8))
            (canon lift (core func $invoke) (memory $memory) (realloc $alloc))))
    "#,
    )
    .unwrap();
    let digest = hex::encode(Sha256::digest(&artifact));
    let manifest = format!(
        r#"manifest_version: 1
plugin_id: fixture.wasi
plugin_version: 1.0.0
publisher_id: fixture
key_id: fixture
runtime_kind: wasm
target_platforms: [windows-{}]
host_api_range: ^1
protocol_version: codeagent.v1.worker
capabilities:
  - {{ capability_type: tool, name: count_characters, service_version: 1 }}
conflicts: [fixture.worker]
config_schema: schema/config.json
state_schema: schema/state.json
replace_policy: fixed
state_migration: none
health_policy: {{ window_seconds: 5, error_rate_percent: 5, p95_baseline_multiplier: 2, cooldown_seconds: 10 }}
resources: {{ memory_bytes: 65536, fuel: 100000, concurrency: 1, deadline_seconds: 1 }}
artifact_sha256: {digest}
"#,
        env::consts::ARCH
    );
    let parsed = PluginManifest::from_yaml(&manifest).unwrap();
    let checksums = serde_json::json!({"plugin.wasm": digest}).to_string();
    let signature = SigningKey::from_bytes(&[7; 32])
        .sign(&zip_signing_payload(&parsed, checksums.as_bytes()).unwrap())
        .to_bytes();
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (path, bytes) in [
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", checksums.as_bytes()),
        ("signature.sig", signature.as_slice()),
        ("plugin.wasm", artifact.as_slice()),
    ] {
        archive
            .start_file(path, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(bytes).unwrap();
    }
    let path = root.join("wasi-conflict.zip");
    std::fs::write(&path, archive.finish().unwrap().into_inner()).unwrap();
    install_local_plugin(root, &path, trust).unwrap();
}
