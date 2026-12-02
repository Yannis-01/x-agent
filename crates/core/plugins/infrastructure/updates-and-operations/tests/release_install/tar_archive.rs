use super::{
    ActivationOutcome, Build, Phase, PrepareOutcome, ReleaseInstall, build, signed_archive,
    signing_key,
};
use ed25519_dalek::Signer;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
};

const BUILD_STAMP: u64 = 1_795_507_200; // 2026-11-24T08:00:00Z

pub(super) fn signed_tar(build: &Build, server: &[u8]) -> (Vec<u8>, [u8; 64]) {
    let archive = tar_release(build, server, None);
    let signature = sign(&archive, b"codeagent.release-tar-zst.v1\0");
    (archive, signature)
}

#[test]
fn signed_tar_stages_and_activates_with_authenticated_build_time() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let current = build("3.0.1", 'b');
    let server = b"#!/bin/sh\nexit 0\n";
    let (archive, signature) = signed_tar(&current, server);
    let key = signing_key().verifying_key().to_bytes();
    let digest = hex::encode(Sha256::digest(&archive));
    assert_eq!(
        install
            .prepare(
                archive.as_slice(),
                &signature,
                &key,
                Some(&digest),
                Some(&current)
            )
            .unwrap(),
        PrepareOutcome::Staged
    );
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let pointer: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join("current.json")).unwrap()).unwrap();
    assert_eq!(pointer["buildTime"], "2026-11-24T08:00:00Z");
    assert_eq!(pointer["commitId"], current.commit_id);
    assert_eq!(install.launch(&["--health-check"], || false).unwrap(), 0);
}

#[test]
fn signed_tar_rejects_unsafe_members_and_zip_domain_signatures() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let candidate = build("3.0.1", 'b');
    let key = signing_key().verifying_key().to_bytes();
    for (damage, domain) in [
        (
            Some("symlink"),
            b"codeagent.release-tar-zst.v1\0".as_slice(),
        ),
        (
            Some("duplicate"),
            b"codeagent.release-tar-zst.v1\0".as_slice(),
        ),
        (
            Some("mismatch"),
            b"codeagent.release-tar-zst.v1\0".as_slice(),
        ),
        (
            Some("trailer"),
            b"codeagent.release-tar-zst.v1\0".as_slice(),
        ),
        (None, b"codeagent.release-zip.v1\0".as_slice()),
    ] {
        let archive = tar_release(&candidate, b"fixture", damage);
        let signature = sign(&archive, domain);
        assert!(
            install
                .prepare(archive.as_slice(), &signature, &key, None, Some(&candidate))
                .is_err(),
            "{damage:?}",
        );
        assert!(install.current().unwrap().is_none());
        assert_eq!(install.status().unwrap().state, Phase::Failed);
        let version = root.path().join("versions").join(&candidate.version);
        match fs::read_dir(version) {
            Ok(mut members) => assert!(members.next().is_none(), "{damage:?}"),
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{damage:?}"),
        }
    }
}

fn sign(archive: &[u8], domain: &[u8]) -> [u8; 64] {
    let mut signed = domain.to_vec();
    signed.extend_from_slice(&Sha256::digest(archive));
    signing_key().sign(&signed).to_bytes()
}

fn tar_release(build: &Build, server: &[u8], damage: Option<&str>) -> Vec<u8> {
    let (zip, _) = signed_archive(build, server, None);
    let mut source = zip::ZipArchive::new(Cursor::new(zip)).unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    for index in 0..source.len() {
        let mut member = source.by_index(index).unwrap();
        let name = member.name().unwrap().into_owned();
        let mut header = tar::Header::new_ustar();
        header.set_mode(member.unix_mode().unwrap() & 0o777);
        header.set_mtime(if name == "release.json" {
            BUILD_STAMP
        } else {
            0
        });
        let mut bytes = Vec::new();
        member.read_to_end(&mut bytes).unwrap();
        if name == "config/default.yaml" && damage == Some("mismatch") {
            bytes[0] ^= 1;
        }
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(bytes.len() as u64);
        if name == "config/default.yaml" && damage == Some("symlink") {
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            tar.append_link(&mut header, name, "../outside").unwrap();
        } else {
            tar.append_data(&mut header, &name, bytes.as_slice())
                .unwrap();
            if name == "config/default.yaml" && damage == Some("duplicate") {
                tar.append_data(&mut header, &name, bytes.as_slice())
                    .unwrap();
            }
        }
    }
    let mut bytes = tar.into_inner().unwrap();
    if damage == Some("trailer") {
        bytes.extend([1; 512]);
    }
    zstd::encode_all(bytes.as_slice(), 1).unwrap()
}
