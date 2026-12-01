use super::signing_key;
use codeagent_plugin_updates_and_operations::release_install::{
    ActivationOutcome, Build, Phase, ReleaseInstall, native_package_type,
};
use ed25519_dalek::Signer;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

const FIXTURE: &[u8] = include_bytes!("../fixtures/linux_installer/upgrade.run");
const X64_DOMAIN: &[u8] = b"codeagent.release-linux-x64-installer.v1\0";
const ARM_DOMAIN: &[u8] = b"codeagent.release-linux-arm64-installer.v1\0";

/// 夹具的后台子进程只等待显式释放；测试失败或超时时也要回收它。
struct ReleaseInstaller(PathBuf);

impl ReleaseInstaller {
    fn release(&self) {
        fs::write(&self.0, b"exit").unwrap();
    }
}

impl Drop for ReleaseInstaller {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, b"exit");
    }
}

struct InstallerFixture {
    _temporary: tempfile::TempDir,
    root: PathBuf,
    install: ReleaseInstall,
    installer: PathBuf,
    signature: PathBuf,
    old: Build,
    prior: Build,
}

impl InstallerFixture {
    fn new(mode: &str) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("CodeAgent 安装测试");
        let install = ReleaseInstall::open(&root).unwrap();
        let old = Build::new("3.0.0", &"a".repeat(40)).unwrap();
        let prior = Build::new("2.0.0", &"b".repeat(40)).unwrap();
        for (name, build) in [("current.json", &old), ("previous.json", &prior)] {
            let dir = root
                .join("versions")
                .join(&build.version)
                .join(&build.commit_id);
            let program = dir.join("bin/codeagent-core");
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(dir.join("install.complete"), b"ok").unwrap();
            fs::write(root.join(name), serde_json::to_vec(build).unwrap()).unwrap();
        }
        fs::write(root.join("codeagent-linux-installer-fixture"), mode).unwrap();
        fs::write(
            root.join("release-public-key.hex"),
            hex::encode(signing_key().verifying_key().to_bytes()),
        )
        .unwrap();
        let installer = temporary.path().join("upgrade.run");
        fs::write(&installer, FIXTURE).unwrap();
        let signature = temporary.path().join("upgrade.run.sig");
        let fixture = Self {
            _temporary: temporary,
            root,
            install,
            installer,
            signature,
            old,
            prior,
        };
        fixture.sign(native_domain());
        fixture
    }

    fn sign(&self, domain: &[u8]) {
        let digest = Sha256::digest(fs::read(&self.installer).unwrap());
        let message = [domain, digest.as_slice()].concat();
        fs::write(&self.signature, signing_key().sign(&message).to_bytes()).unwrap();
    }

    fn prepare(&self) -> Output {
        let task = self.root.join("updates/update-task.json");
        fs::write(
            &task,
            serde_json::to_vec(&json!({
                "currentVersion": self.old.version,
                "currentCommitId": self.old.commit_id,
                "candidateVersion": "4.0.0",
                "candidateCommitId": null,
                "packageType": native_package_type(),
                "downloadUrl": "https://releases.invalid/signed/opaque-object?token=fixture",
                "localPath": self.installer,
            }))
            .unwrap(),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_codeagent-updater"))
            .args(["prepare", "--root"])
            .arg(&self.root)
            .env("CODEAGENT3_CONFIG_DIR", &self.root)
            .env_remove("CODEAGENT_UPDATE_PACKAGE_TYPE")
            .output()
            .unwrap();
        assert!(!task.exists());
        output
    }

    fn stage(&self) {
        let output = self.prepare();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status = self.install.status_report().unwrap();
        assert_eq!(status["state"], "STAGED");
        assert_eq!(status["candidate_package_type"], native_package_type());
        assert_eq!(status["candidate_commit_id"], json!(null));
        assert_eq!(self.install.current().unwrap().as_ref(), Some(&self.old));
        assert!(!self.root.join("installer-started").exists());
    }

    fn assert_restored(&self) {
        assert_eq!(self.install.status().unwrap().state, Phase::RolledBack);
        assert_eq!(self.install.current().unwrap().as_ref(), Some(&self.old));
        assert_eq!(self.install.previous().unwrap().as_ref(), Some(&self.prior));
        assert!(!self.root.join("updates/staged-installer.run").exists());
        assert!(
            !fs::read_dir(self.root.join("updates"))
                .unwrap()
                .flatten()
                .any(|entry| {
                    entry
                        .file_name()
                        .as_encoded_bytes()
                        .starts_with(b".codeagent-installer-exec-")
                })
        );
    }
}

fn native_domain() -> &'static [u8] {
    match std::env::consts::ARCH {
        "x86_64" => X64_DOMAIN,
        "aarch64" => ARM_DOMAIN,
        arch => panic!("unsupported fixture target {arch}"),
    }
}

#[test]
fn linux_upgrade_promotes_the_verified_script_and_rolls_back_unhealthy_or_changed_bytes() {
    let good = InstallerFixture::new("healthy");
    good.stage();
    let repeat = good.prepare();
    assert!(
        repeat.status.success(),
        "{}",
        String::from_utf8_lossy(&repeat.stderr)
    );
    assert_eq!(
        good.install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let installed = good.install.current().unwrap().unwrap();
    assert_eq!(
        (installed.version.as_str(), installed.commit_id.as_str()),
        ("4.0.0", "ccccccc")
    );
    assert_eq!(good.install.previous().unwrap().as_ref(), Some(&good.old));

    let unhealthy = InstallerFixture::new("unhealthy");
    unhealthy.stage();
    assert_eq!(
        unhealthy.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert!(unhealthy.root.join("installer-started").exists());
    unhealthy.assert_restored();

    let changed = InstallerFixture::new("healthy");
    changed.stage();
    fs::OpenOptions::new()
        .append(true)
        .open(changed.root.join("updates/staged-installer.run"))
        .unwrap()
        .write_all(b"\n# changed after prepare\n")
        .unwrap();
    assert_eq!(
        changed.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert!(!changed.root.join("installer-started").exists());
    changed.assert_restored();

    // 托管启动器无法启动只含 codeagent-core 的旧布局，安装器运行后仍需回滚。
    let legacy = InstallerFixture::new("legacy-layout");
    legacy.stage();
    assert_eq!(
        legacy.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert!(legacy.root.join("installer-started").exists());
    legacy.assert_restored();
}

#[test]
fn linux_upgrade_rejects_an_installer_signed_for_the_other_architecture() {
    let fixture = InstallerFixture::new("healthy");
    fixture.sign(if native_domain() == ARM_DOMAIN {
        X64_DOMAIN
    } else {
        ARM_DOMAIN
    });
    let output = fixture.prepare();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("release signature does not match"));
    assert_eq!(fixture.install.status().unwrap().state, Phase::Failed);
    assert!(!fixture.root.join("updates/staged-installer.run").exists());
}

#[test]
fn linux_launcher_waits_for_the_installer_group_to_release_the_operation_lock_after_a_crash() {
    let fixture = InstallerFixture::new("interrupted");
    fixture.stage();
    let release = ReleaseInstaller(fixture.root.join("installer-exit"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent-launcher"))
        .arg("--root")
        .arg(&fixture.root)
        .spawn()
        .unwrap();
    let marker = fixture.root.join("installer-started");
    let until = Instant::now() + Duration::from_secs(8);
    while !Path::new(&marker).is_file() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "launcher exited before installer started"
        );
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("installer did not publish its pointer");
        }
        thread::sleep(Duration::from_millis(15));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(
        fixture.install.activate_pending().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(fixture.install.current().unwrap().unwrap().version, "4.0.0");
    release.release();
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        match fixture.install.activate_pending() {
            Ok(outcome) => {
                assert_eq!(outcome, ActivationOutcome::RolledBack);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                thread::sleep(Duration::from_millis(25));
            }
            result => panic!("activation did not recover: {result:?}"),
        }
    }
    fixture.assert_restored();
}
