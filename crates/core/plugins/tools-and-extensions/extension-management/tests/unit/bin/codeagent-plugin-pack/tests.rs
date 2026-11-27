use super::*;
use codeagent_plugin_extension_management::{
    CertificationChecks, CertificationReport, CertificationRisk, CertificationSubject,
    HostCompatibility,
};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

fn fixture(input: &Path) -> io::Result<()> {
    let artifact = b"test-only synthetic Worker";
    fs::write(input.join("worker.exe"), artifact)?;
    fs::create_dir(input.join("schemas"))?;
    fs::write(input.join("schemas/config.json"), b"{}")?;
    fs::write(input.join("schemas/state.json"), b"{}")?;
    fs::write(
        input.join("manifest.yaml"),
        format!(
            r#"
manifest_version: 1
plugin_id: fixture.release
plugin_version: 1.0.0
publisher_id: fixture
key_id: fixture-only
runtime_kind: worker
target_platforms: [windows-x86_64]
host_api_range: "^1.0"
protocol_version: codeagent.v1.worker
capabilities: [{{capability_type: tool, name: uppercase, service_version: 1}}]
config_schema: schemas/config.json
state_schema: schemas/state.json
replace_policy: allowlisted
state_migration: none
health_policy: {{window_seconds: 300, error_rate_percent: 5, p95_baseline_multiplier: 2, cooldown_seconds: 60}}
resources: {{memory_bytes: 1048576, fuel: 100000, concurrency: 1, deadline_seconds: 60}}
artifact_sha256: {}
"#,
            hex::encode(Sha256::digest(artifact))
        ),
    )
}

#[test]
fn signed_plugin_zip_is_deterministic_and_verified_by_the_host() {
    let input = tempfile::tempdir().unwrap();
    fixture(input.path()).unwrap();
    let package = PluginDraft::read(input.path()).unwrap();
    // 固定的公开夹具种子只用于回归，生产工具不读取任何私钥。
    let signing = SigningKey::from_bytes(&[7; 32]);
    let key = signing.verifying_key().to_bytes();
    let signature = signing.sign(&package.signing_message().unwrap()).to_bytes();
    let archive = package.assemble(&signature, key).unwrap();
    assert_eq!(archive, package.assemble(&signature, key).unwrap());
    let verified = verify_zip_package(&archive, &trust("fixture-only", key).unwrap()).unwrap();
    assert_eq!(verified.plugin().manifest.plugin_id, "fixture.release");
    assert!(package.assemble(&[0; 64], key).is_err());

    fs::write(input.path().join("schemas/state.json"), b"true").unwrap();
    assert!(
        PluginDraft::read(input.path())
            .unwrap()
            .assemble(&signature, key)
            .is_err()
    );
}

#[test]
fn prepare_rejects_manifest_paths_escaping_the_source_before_opening_assets() {
    let input = tempfile::tempdir().unwrap();
    fixture(input.path()).unwrap();
    let manifest = input.path().join("manifest.yaml");
    let source = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        source.replace("schemas/config.json", "../outside.json"),
    )
    .unwrap();
    assert!(PluginDraft::read(input.path()).is_err());
}

#[test]
fn production_commands_bind_signed_certification_to_locked_inputs() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fixture(root).unwrap();
    let manifest = root.join("manifest.yaml");
    let source = fs::read_to_string(&manifest).unwrap();
    let platform = format!("{}-{}", env::consts::OS, env::consts::ARCH);
    fs::write(&manifest, source.replace("windows-x86_64", &platform)).unwrap();
    let package = PluginDraft::read(root).unwrap();
    let publisher = SigningKey::from_bytes(&[7; 32]);
    let publisher_public = publisher.verifying_key().to_bytes();
    let package_signature = publisher.sign(&package.signing_message().unwrap());
    let archive_bytes = package
        .assemble(&package_signature.to_bytes(), publisher_public)
        .unwrap();
    let archive = root.join("fixture.zip");
    fs::write(&archive, &archive_bytes).unwrap();
    let verified = verify_zip_package(
        &archive_bytes,
        &trust("fixture-only", publisher_public).unwrap(),
    )
    .unwrap();
    let dependencies = root.join("deps.lock");
    let runtime = root.join("runtime.lock");
    fs::write(&dependencies, b"certification test dependencies").unwrap();
    fs::write(&runtime, b"certification test runtime").unwrap();
    let subject = CertificationSubject::from_verified_package(
        &verified,
        &HostCompatibility::default(),
        &fs::read(&dependencies).unwrap(),
        &fs::read(&runtime).unwrap(),
        CertificationRisk::Medium,
    )
    .unwrap();
    let evidence = root.join("report.json");
    let report = CertificationReport {
        format_version: 1,
        report_id: "test-driver.42".into(),
        subject,
        checks: CertificationChecks {
            manifest_signature_and_protocol: true,
            permission_isolation: true,
            locked_dependency_review: true,
            runtime_invocation: true,
            fault_recovery: true,
        },
    };
    fs::write(&evidence, serde_json::to_vec(&report).unwrap()).unwrap();
    let receipt = root.join("receipt.json");
    let payload = root.join("payload.bin");
    let signature = root.join("receipt.sig");
    let expiry = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 60)
        .to_string();
    let public_hex = hex::encode(publisher_public);
    let inputs = [
        archive.to_str().unwrap(),
        "fixture-only",
        public_hex.as_str(),
        dependencies.to_str().unwrap(),
        runtime.to_str().unwrap(),
        "medium",
    ];
    let mut draft = vec!["certification-draft"];
    draft.extend(inputs);
    draft.extend([
        evidence.to_str().unwrap(),
        "quality-key",
        &expiry,
        receipt.to_str().unwrap(),
    ]);
    run(&draft).unwrap();
    run(&[
        "certification-message",
        receipt.to_str().unwrap(),
        payload.to_str().unwrap(),
    ])
    .unwrap();
    let issuer = SigningKey::from_bytes(&[62; 32]);
    fs::write(
        &signature,
        issuer.sign(&fs::read(payload).unwrap()).to_bytes(),
    )
    .unwrap();
    let certification_public = hex::encode(issuer.verifying_key().to_bytes());
    let mut verify = vec!["certification-verify"];
    verify.extend(inputs);
    verify.extend([
        evidence.to_str().unwrap(),
        receipt.to_str().unwrap(),
        signature.to_str().unwrap(),
        "quality-key",
        &certification_public,
    ]);
    run(&verify).unwrap();
    let mut aliased_authority = verify.clone();
    *aliased_authority.last_mut().unwrap() = &public_hex;
    assert_eq!(
        run(&aliased_authority).unwrap_err().to_string(),
        "independent certification authority is required"
    );
    fs::write(&runtime, b"new runtime lock requires new certification").unwrap();
    assert_eq!(
        run(&verify).unwrap_err().to_string(),
        "plugin release requires new certification"
    );
}
