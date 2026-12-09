//! ZIP 签名、内容校验和不安全目录项的回归测试。

use super::*;
use crate::PluginManifestExt as _;
use std::io::{Cursor, Write};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

#[path = "package/installation.rs"]
mod installation;

pub(crate) fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        writer
            .start_file(
                *name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

pub(crate) fn signed_fixture() -> (String, Vec<u8>, [u8; 64], TrustedKeyRing) {
    let artifact = b"fixture only";
    let digest = hex::encode(Sha256::digest(artifact));
    let manifest_yaml = manifest_yaml(&digest);
    let manifest = PluginManifest::from_yaml(&manifest_yaml).unwrap();
    let checksums = serde_json::to_vec(&serde_json::json!({"worker.exe": digest})).unwrap();
    let key = SigningKey::from_bytes(&[7; 32]);
    let signature = key.sign(&zip_signing_payload(&manifest, &checksums).unwrap());
    let mut root = TrustedKeyRing::default();
    root.insert("test-key", key.verifying_key().to_bytes())
        .unwrap();
    (manifest_yaml, checksums, signature.to_bytes(), root)
}

#[test]
fn verifies_compressed_package_and_preserves_audit_digests() {
    let (manifest, checksums, signature, root) = signed_fixture();
    let package = archive(&[
        ("worker.exe", b"fixture only"),
        ("signature.sig", &signature),
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", &checksums),
    ]);
    let verified = verify_zip_package(&package, &root).unwrap();
    assert_eq!(verified.plugin().manifest.plugin_id, "example.tool");
    assert_eq!(
        verified.artifact(),
        ("worker.exe", b"fixture only".as_slice())
    );
    assert_eq!(
        verified.package_sha256(),
        hex::encode(Sha256::digest(&package))
    );
    assert_eq!(
        verified.signature_sha256(),
        hex::encode(Sha256::digest(signature))
    );
    let mut catalog = PluginRouter::default();
    let installed = catalog.register_signed_package(&package, &root).unwrap();
    assert_eq!(installed.package_sha256(), verified.package_sha256());
    assert!(matches!(
        catalog.register_signed_package(&package, &root),
        Err(PackageRegistrationError::Catalog(RouteError::Duplicate))
    ));
    assert!(catalog.manifest("example.tool", "1.2.3").is_ok());
}

#[test]
fn check_signatures_and_content_independently() {
    let (manifest, checksums, signature, root) = signed_fixture();
    let unsigned_changes = [checksums.as_slice(), b" "].concat();
    let package = |checksums: &[u8], artifact: &[u8]| {
        archive(&[
            ("worker.exe", artifact),
            ("signature.sig", &signature),
            ("manifest.yaml", manifest.as_bytes()),
            ("checksums.json", checksums),
        ])
    };
    assert!(matches!(
        verify_zip_package(&package(&unsigned_changes, b"fixture only"), &root),
        Err(ZipPackageError::Verification(
            VerificationError::InvalidSignature
        ))
    ));
    assert!(matches!(
        verify_zip_package(&package(&checksums, b"other bytes"), &root),
        Err(ZipPackageError::ContentDigestMismatch(name)) if name == "worker.exe"
    ));
}

#[test]
fn archive_rejects_unlisted_unsafe_and_symbolic_entries() {
    let (manifest, checksums, signature, root) = signed_fixture();
    for invalid in [
        "surprise.txt",
        "../escape.txt",
        "C:/escape.txt",
        "WORKER.EXE",
    ] {
        let package = archive(&[
            ("worker.exe", b"fixture only"),
            ("signature.sig", &signature),
            ("manifest.yaml", manifest.as_bytes()),
            ("checksums.json", &checksums),
            (invalid, b"extra"),
        ]);
        assert!(verify_zip_package(&package, &root).is_err(), "{invalid}");
    }
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .add_symlink("worker.exe", "target", SimpleFileOptions::default())
        .unwrap();
    let package = writer.finish().unwrap().into_inner();
    assert!(
        matches!(verify_zip_package(&package, &root), Err(ZipPackageError::UnsafeEntry(name)) if name == "worker.exe")
    );
}

#[test]
fn duplicate_keys_in_checksum_list_are_rejected_before_signing() {
    let (manifest_yaml, _, _, _) = signed_fixture();
    let manifest = PluginManifest::from_yaml(&manifest_yaml).unwrap();
    let checksums = format!(
        r#"{{"worker.exe":"{0}","worker.exe":"{0}"}}"#,
        manifest.artifact_sha256
    );
    assert!(matches!(
        zip_signing_payload(&manifest, checksums.as_bytes()),
        Err(ZipPackageError::InvalidChecksums(_))
    ));
}

#[test]
fn a_forwarding_package_view_cannot_claim_verifier_authority() {
    use plugin_framework_contracts::plugin_management::PackageView;
    struct Forged(VerifiedPluginPackage);
    impl PackageView for Forged {
        fn plugin(&self) -> &VerifiedPlugin {
            self.0.plugin()
        }
        fn artifact(&self) -> (&str, &[u8]) {
            self.0.artifact()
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
    let (manifest, checksums, signature, root) = signed_fixture();
    let bytes = archive(&[
        ("worker.exe", b"fixture only"),
        ("signature.sig", &signature),
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", &checksums),
    ]);
    let forged = Forged(verify_zip_package(&bytes, &root).unwrap());
    let mut router = PluginRouter::default();
    assert_eq!(
        router.register_verified_package(&forged),
        Err(RouteError::UnverifiedPackage)
    );
    assert_eq!(
        router.bind_verified_package(&forged),
        Err(RouteError::UnverifiedPackage)
    );
    router.bind_verified_package(&forged.0).unwrap();
    assert_eq!(
        router.bind_verified_package(&forged),
        Err(RouteError::UnverifiedPackage)
    );
}
