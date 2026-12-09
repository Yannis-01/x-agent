use super::*;
use crate::PluginManifestExt as _;
use crate::tests::package::{archive, signed_fixture};
use crate::{
    HostCompatibility, PluginManifest, VerifiedPluginPackage, verify_zip_package,
    zip_signing_payload,
};
use ed25519_dalek::{Signer, SigningKey};

fn package() -> (VerifiedPluginPackage, TrustedKeyRing) {
    let (manifest, checksums, signature, trust) = signed_fixture();
    let zip = archive(&[
        ("worker.exe", b"fixture only"),
        ("signature.sig", &signature),
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", &checksums),
    ]);
    let verified = verify_zip_package(&zip, &trust).unwrap();
    (verified, trust)
}

fn subject(
    package: &VerifiedPluginPackage,
    dependency: &[u8],
    runtime: &[u8],
    risk: CertificationRisk,
) -> CertificationSubject {
    CertificationSubject::from_verified_package(
        package,
        &HostCompatibility::default(),
        dependency,
        runtime,
        risk,
    )
    .unwrap()
}

fn report(subject: CertificationSubject) -> CertificationReport {
    CertificationReport {
        format_version: 1,
        report_id: "fixture.release.42".into(),
        subject,
        checks: CertificationChecks {
            manifest_signature_and_protocol: true,
            permission_isolation: true,
            locked_dependency_review: true,
            runtime_invocation: true,
            fault_recovery: true,
        },
    }
}

#[test]
fn authenticates_exact_report_and_requires_recertification_on_changed_locks_or_time() {
    let (package, publisher_trust) = package();
    let baseline = subject(
        &package,
        b"known dependencies",
        b"runtime-image@locked-1",
        CertificationRisk::Medium,
    );
    let evidence = serde_json::to_vec(&report(baseline.clone())).unwrap();
    let draft =
        CertificationReceipt::issue_draft(baseline.clone(), "qa", &evidence, 100, 300).unwrap();
    // 独立固定测试向量，仅用于测试制造可复查的认证签名。
    let issuer = SigningKey::from_bytes(&[62; 32]);
    let signature = issuer.sign(&draft.signing_message().unwrap()).to_bytes();
    let mut authority = TrustedKeyRing::default();
    authority
        .insert("qa", issuer.verifying_key().to_bytes())
        .unwrap();
    assert_eq!(
        draft
            .verify(&signature, &authority, &evidence, &baseline, 100)
            .unwrap(),
        CertificationStatus::Certified
    );
    let changed = subject(
        &package,
        b"new dependencies",
        b"runtime-image@locked-2",
        CertificationRisk::High,
    );
    assert_eq!(
        draft
            .verify(&signature, &authority, &evidence, &changed, 300)
            .unwrap(),
        CertificationStatus::RecertificationRequired {
            reasons: vec![
                RecertificationReason::DependencyLockChanged,
                RecertificationReason::RuntimeLockChanged,
                RecertificationReason::RiskChanged,
                RecertificationReason::OutsideValidityWindow
            ]
        }
    );
    assert!(matches!(
        draft.verify(&signature, &publisher_trust, &evidence, &baseline, 101),
        Err(CertificationError::Signature(_))
    ));
    let tampered = [evidence.as_slice(), b"\n"].concat();
    assert!(matches!(
        draft.verify(&signature, &authority, &tampered, &baseline, 101),
        Err(CertificationError::ReportDigestMismatch)
    ));
    let mut changed_receipt = draft;
    changed_receipt.expires_at_unix_seconds = 301;
    assert!(matches!(
        changed_receipt.verify(&signature, &authority, &evidence, &baseline, 101),
        Err(CertificationError::Signature(_))
    ));
}

#[test]
fn refuses_failed_reports_wrong_subjects_and_lowered_risk() {
    let (package, _) = package();
    let actual = subject(
        &package,
        b"dependency",
        b"runtime",
        CertificationRisk::Medium,
    );
    let wrong = subject(
        &package,
        b"different dependency",
        b"runtime",
        CertificationRisk::Medium,
    );
    let mut conflicting = report(wrong);
    let issue = |report: &CertificationReport| {
        CertificationReceipt::issue_draft(
            actual.clone(),
            "qa",
            &serde_json::to_vec(report).unwrap(),
            100,
            200,
        )
    };
    assert!(matches!(
        issue(&conflicting),
        Err(CertificationError::ReportSubjectMismatch)
    ));
    conflicting.subject = actual.clone();
    conflicting.checks.permission_isolation = false;
    assert!(matches!(
        issue(&conflicting),
        Err(CertificationError::InvalidEvidence)
    ));
    assert!(matches!(
        CertificationSubject::from_verified_package(
            &package,
            &HostCompatibility::default(),
            b"dependency",
            b"runtime",
            CertificationRisk::Low
        ),
        Err(CertificationError::RiskTooLow)
    ));
}

#[test]
fn changing_package_bytes_version_permissions_or_host_requires_new_certification() {
    let (plugin, _) = package();
    let original = subject(
        &plugin,
        b"dependency",
        b"runtime",
        CertificationRisk::Medium,
    );
    let evidence = serde_json::to_vec(&report(original.clone())).unwrap();
    let receipt = CertificationReceipt::issue_draft(original, "qa", &evidence, 100, 200).unwrap();
    let authority = SigningKey::from_bytes(&[62; 32]);
    let signature = authority
        .sign(&receipt.signing_message().unwrap())
        .to_bytes();
    let mut authorities = TrustedKeyRing::default();
    authorities
        .insert("qa", authority.verifying_key().to_bytes())
        .unwrap();

    let (manifest, checksums, publisher_signature, publisher) = signed_fixture();
    // 原签名内容不变，但 ZIP 字节变化时不允许复用旧工件的测试结论。
    let repacked = archive(&[
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", &checksums),
        ("worker.exe", b"fixture only"),
        ("signature.sig", &publisher_signature),
    ]);
    let repacked = verify_zip_package(&repacked, &publisher).unwrap();
    let current = subject(
        &repacked,
        b"dependency",
        b"runtime",
        CertificationRisk::Medium,
    );
    assert_eq!(
        receipt
            .verify(&signature, &authorities, &evidence, &current, 101)
            .unwrap(),
        CertificationStatus::RecertificationRequired {
            reasons: vec![RecertificationReason::PluginReleaseChanged]
        }
    );

    let edited = manifest
        .replace("plugin_version: 1.2.3", "plugin_version: 1.2.4")
        .replace("filesystem_write: []", "filesystem_write: [workspace]");
    let declaration = PluginManifest::from_yaml(&edited).unwrap();
    let edited_signature = SigningKey::from_bytes(&[7; 32])
        .sign(&zip_signing_payload(&declaration, &checksums).unwrap())
        .to_bytes();
    let edited = archive(&[
        ("manifest.yaml", edited.as_bytes()),
        ("checksums.json", &checksums),
        ("worker.exe", b"fixture only"),
        ("signature.sig", &edited_signature),
    ]);
    let edited = verify_zip_package(&edited, &publisher).unwrap();
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let host = HostCompatibility::new("1.1.0", &platform, "codeagent.v1.worker").unwrap();
    let current = CertificationSubject::from_verified_package(
        &edited,
        &host,
        b"dependency",
        b"runtime",
        CertificationRisk::High,
    )
    .unwrap();
    assert_eq!(
        receipt
            .verify(&signature, &authorities, &evidence, &current, 101)
            .unwrap(),
        CertificationStatus::RecertificationRequired {
            reasons: vec![
                RecertificationReason::PluginReleaseChanged,
                RecertificationReason::HostContractChanged,
                RecertificationReason::PermissionSetChanged,
                RecertificationReason::RiskChanged,
            ]
        }
    );
}
