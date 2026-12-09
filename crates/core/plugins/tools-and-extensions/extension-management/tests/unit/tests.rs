use super::*;
use crate::PluginManifestExt as _;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

#[path = "tests/dependencies.rs"]
mod dependencies;
#[path = "tests/native.rs"]
mod native;
#[path = "tests/package.rs"]
pub(crate) mod package;
#[path = "tests/upgrade.rs"]
mod upgrade;

fn manifest_yaml(digest: &str) -> String {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    format!(
        r#"
manifest_version: 1
plugin_id: example.tool
plugin_version: 1.2.3
publisher_id: test.publisher
key_id: test-key
runtime_kind: worker
target_platforms: [{platform}]
host_api_range: ">=1.0.0 <2.0.0"
protocol_version: codeagent.v1.worker
capabilities:
  - capability_type: tool
    name: filesystem.read
    service_version: 1
required_services: []
optional_services: []
conflicts: []
permissions:
  filesystem_read: [workspace]
  filesystem_write: []
  network_allow: []
  process_spawn: false
  secrets: []
config_schema: schemas/config.schema.json
state_schema: schemas/state.schema.json
replace_policy: allowlisted
state_migration: supported
health_policy:
  window_seconds: 300
  error_rate_percent: 5
  p95_baseline_multiplier: 2
  cooldown_seconds: 60
resources:
  memory_bytes: 1048576
  fuel: 100000
  concurrency: 1
  deadline_seconds: 60
artifact_sha256: {digest}
"#
    )
}

#[test]
fn strict_manifest_rejects_unknown_fields() {
    let yaml = format!("{}unexpected: true\n", manifest_yaml(&"0".repeat(64)));
    assert!(matches!(
        PluginManifest::from_yaml(&yaml),
        Err(ManifestError::InvalidYaml(_))
    ));
}

#[test]
fn nested_permission_syntax_preserves_the_signed_canonical_manifest() {
    let flat = manifest_yaml(&"0".repeat(64));
    let nested = flat.replace(
        "  filesystem_read: [workspace]\n  filesystem_write: []\n  network_allow: []\n  process_spawn: false",
        "  filesystem:\n    read: [workspace]\n    write: []\n  network:\n    allow: []\n  process:\n    spawn: false",
    );
    let flat = PluginManifest::from_yaml(&flat).unwrap();
    let parsed = PluginManifest::from_yaml(&nested).unwrap();
    assert_eq!(
        parsed.canonical_bytes().unwrap(),
        flat.canonical_bytes().unwrap()
    );
    let mixed = nested.replace("  secrets: []", "  filesystem_read: []\n  secrets: []");
    assert!(matches!(
        PluginManifest::from_yaml(&mixed),
        Err(ManifestError::InvalidYaml(_))
    ));
}

#[test]
fn verifies_ed25519_signature_and_artifact_digest() {
    let artifact = b"worker-binary";
    let digest = hex::encode(Sha256::digest(artifact));
    let yaml = manifest_yaml(&digest);
    let manifest = PluginManifest::from_yaml(&yaml).unwrap();
    let mut payload = manifest.canonical_bytes().unwrap();
    payload.extend_from_slice(b"\n");
    payload.extend_from_slice(digest.as_bytes());
    let signing_key = SigningKey::from_bytes(&[7; 32]);
    let mut trust_root = TrustedKeyRing::default();
    trust_root
        .insert("test-key", signing_key.verifying_key().to_bytes())
        .unwrap();
    let signature = signing_key.sign(&payload);
    let verified = verify_package(&yaml, artifact, &signature.to_bytes(), &trust_root).unwrap();
    assert_eq!(verified.manifest.plugin_id, "example.tool");
    assert_eq!(verified.artifact_sha256, digest);
}

#[test]
fn rejects_unknown_key_and_tampered_artifact() {
    let artifact = b"worker-binary";
    let digest = hex::encode(Sha256::digest(artifact));
    let yaml = manifest_yaml(&digest);
    let signing_key = SigningKey::from_bytes(&[7; 32]);
    let manifest = PluginManifest::from_yaml(&yaml).unwrap();
    let mut payload = manifest.canonical_bytes().unwrap();
    payload.extend_from_slice(b"\n");
    payload.extend_from_slice(digest.as_bytes());
    let signature = signing_key.sign(&payload);
    let mut trust_root = TrustedKeyRing::default();
    assert!(matches!(
        verify_package(&yaml, artifact, &signature.to_bytes(), &trust_root),
        Err(VerificationError::UnknownKey(_))
    ));
    trust_root
        .insert("test-key", signing_key.verifying_key().to_bytes())
        .unwrap();
    assert_eq!(
        verify_package(&yaml, b"tampered", &signature.to_bytes(), &trust_root),
        Err(VerificationError::ArtifactDigestMismatch)
    );
}

#[test]
fn lifecycle_serializes_start_drain_and_revoke() {
    let mut lifecycle = LifecycleController::new();
    lifecycle.transition(LifecycleState::Starting).unwrap();
    lifecycle.transition(LifecycleState::Active).unwrap();
    lifecycle.transition(LifecycleState::Draining).unwrap();
    lifecycle.transition(LifecycleState::Stopped).unwrap();
    assert_eq!(lifecycle.state(), LifecycleState::Stopped);
    assert!(lifecycle.transition(LifecycleState::Active).is_err());
}

#[test]
fn isolation_profile_uses_manifest_limits() {
    let manifest = PluginManifest::from_yaml(&manifest_yaml(&"0".repeat(64))).unwrap();
    let profile = IsolationProfile::from_manifest(&manifest).unwrap();
    assert_eq!(profile.kind, IsolationKind::Worker);
    assert_eq!(profile.concurrency, 1);
    assert_eq!(profile.deadline_seconds, 60);
}

#[test]
fn rejects_invalid_capability_and_health_limits() {
    let invalid_capability =
        manifest_yaml(&"0".repeat(64)).replace("service_version: 1", "service_version: 0");
    assert_eq!(
        PluginManifest::from_yaml(&invalid_capability).unwrap_err(),
        ManifestError::MissingField("capabilities")
    );

    let invalid_health =
        manifest_yaml(&"0".repeat(64)).replace("error_rate_percent: 5", "error_rate_percent: 101");
    assert_eq!(
        PluginManifest::from_yaml(&invalid_health).unwrap_err(),
        ManifestError::InvalidHealthPolicy
    );
}

#[test]
fn lifecycle_can_restart_after_stop_or_failure() {
    let mut stopped = LifecycleController::new();
    stopped.transition(LifecycleState::Starting).unwrap();
    stopped.transition(LifecycleState::Active).unwrap();
    stopped.transition(LifecycleState::Draining).unwrap();
    stopped.transition(LifecycleState::Stopped).unwrap();
    stopped.transition(LifecycleState::Starting).unwrap();

    let mut failed = LifecycleController::new();
    failed.transition(LifecycleState::Starting).unwrap();
    failed.transition(LifecycleState::Failed).unwrap();
    failed.transition(LifecycleState::Starting).unwrap();
}

fn verified_manifest(version: &str) -> VerifiedPlugin {
    let manifest = manifest_yaml(&"0".repeat(64)).replace("1.2.3", version);
    VerifiedPlugin {
        manifest: PluginManifest::from_yaml(&manifest).unwrap(),
        artifact_sha256: "0".repeat(64),
    }
}

#[test]
fn router_promotes_new_version_and_drains_old_route() {
    let mut router = PluginRouter::default();
    router.register(verified_manifest("1.2.3")).unwrap();
    router.register(verified_manifest("1.3.0")).unwrap();
    router.start("example.tool", "1.2.3").unwrap();
    router.confirm_ready("example.tool", "1.2.3").unwrap();
    router.promote("example.tool", "1.2.3").unwrap();
    assert_eq!(router.routed_version("example.tool").unwrap(), "1.2.3");

    router.start("example.tool", "1.3.0").unwrap();
    router.confirm_ready("example.tool", "1.3.0").unwrap();
    router.promote("example.tool", "1.3.0").unwrap();
    assert_eq!(router.routed_version("example.tool").unwrap(), "1.3.0");
}

#[test]
fn turn_pin_survives_route_change_and_rejects_duplicate_pin() {
    let mut router = PluginRouter::default();
    router.register(verified_manifest("1.2.3")).unwrap();
    router.register(verified_manifest("1.3.0")).unwrap();
    router.start("example.tool", "1.2.3").unwrap();
    router.confirm_ready("example.tool", "1.2.3").unwrap();
    router.promote("example.tool", "1.2.3").unwrap();
    let pins = router.pin_turn("turn-1", &["example.tool"]).unwrap();
    assert_eq!(pins["example.tool"], "1.2.3");

    router.start("example.tool", "1.3.0").unwrap();
    router.confirm_ready("example.tool", "1.3.0").unwrap();
    router.promote("example.tool", "1.3.0").unwrap();
    assert_eq!(router.turn_pins("turn-1").unwrap()["example.tool"], "1.2.3");
    assert_eq!(
        router.pin_turn("turn-1", &["example.tool"]),
        Err(RouteError::TurnAlreadyPinned)
    );
    assert!(router.release_turn("turn-1"));
    assert!(!router.release_turn("turn-1"));
}

#[test]
fn revoked_version_is_not_available_for_new_turns() {
    let mut router = PluginRouter::default();
    router.register(verified_manifest("1.2.3")).unwrap();
    router.start("example.tool", "1.2.3").unwrap();
    router.confirm_ready("example.tool", "1.2.3").unwrap();
    router.promote("example.tool", "1.2.3").unwrap();
    router.revoke("example.tool", "1.2.3").unwrap();
    assert_eq!(
        router.routed_version("example.tool"),
        Err(RouteError::NoRoutedVersion)
    );
}

#[test]
fn revoking_draining_version_keeps_current_route() {
    let mut router = PluginRouter::default();
    router.register(verified_manifest("1.2.3")).unwrap();
    router.register(verified_manifest("1.3.0")).unwrap();
    router.start("example.tool", "1.2.3").unwrap();
    router.confirm_ready("example.tool", "1.2.3").unwrap();
    router.promote("example.tool", "1.2.3").unwrap();
    router.start("example.tool", "1.3.0").unwrap();
    router.confirm_ready("example.tool", "1.3.0").unwrap();
    router.promote("example.tool", "1.3.0").unwrap();
    router.revoke("example.tool", "1.2.3").unwrap();
    assert_eq!(router.routed_version("example.tool").unwrap(), "1.3.0");
}
