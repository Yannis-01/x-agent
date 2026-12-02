use codeagent_plugin_updates_and_operations::release_install::{
    ActivationOutcome, Build, Phase, ReleaseInstall,
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
use windows_sys::Win32::{
    Foundation::{ERROR_ELEVATION_REQUIRED, FILETIME, WAIT_OBJECT_0},
    System::{
        SystemInformation::GetTickCount64,
        Threading::{
            GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        },
    },
};

#[repr(C)]
struct BootInformation {
    identifier: windows_sys::core::GUID,
    firmware_type: u32,
    flags: u64,
}

fn current_boot_identifier() -> String {
    let mut information = BootInformation {
        identifier: windows_sys::core::GUID::from_u128(0),
        firmware_type: 0,
        flags: 0,
    };
    let mut returned = 0;
    let status = unsafe {
        NtQuerySystemInformation(
            90,
            (&mut information as *mut BootInformation).cast(),
            size_of::<BootInformation>() as u32,
            &mut returned,
        )
    };
    assert!(status >= 0);
    let identifier = information.identifier;
    format!(
        "{:08x}-{:04x}-{:04x}-{}-{}",
        identifier.data1,
        identifier.data2,
        identifier.data3,
        identifier.data4[..2]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        identifier.data4[2..]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    )
}

struct InstallerFixture {
    _temporary: tempfile::TempDir,
    root: PathBuf,
    install: ReleaseInstall,
    public_key: String,
    old: Build,
    prior: Build,
}

impl InstallerFixture {
    fn new(binary: &Path, mode: &str) -> Self {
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
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::copy(binary, dir.join("bin/codeagent-core.exe")).unwrap();
            fs::write(dir.join("install.complete"), b"ok").unwrap();
            fs::write(root.join(name), serde_json::to_vec(build).unwrap()).unwrap();
        }
        fs::write(root.join("codeagent-windows-installer-fixture"), mode).unwrap();
        let public_key = hex::encode(SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes());
        Self {
            _temporary: temporary,
            root,
            install,
            public_key,
            old,
            prior,
        }
    }

    fn prepare(&self, installer: &Path) -> Output {
        let task = self.root.join("updates/update-task.json");
        let private_installer = self.root.join("fixture-installer.exe");
        fs::copy(installer, &private_installer).unwrap();
        let installer = private_installer.as_path();
        let digest: [u8; 32] = Sha256::digest(fs::read(installer).unwrap()).into();
        let mut message = b"codeagent.release-windows-installer.v1\0".to_vec();
        message.extend_from_slice(&digest);
        let signature = SigningKey::from_bytes(&[7; 32]).sign(&message).to_bytes();
        let mut signature_path = installer.as_os_str().to_owned();
        signature_path.push(".sig");
        fs::write(PathBuf::from(signature_path), signature).unwrap();
        fs::write(
            &task,
            serde_json::to_vec(&json!({
                "currentVersion": self.old.version,
                "currentCommitId": self.old.commit_id,
                "candidateVersion": "4.0.0",
                "candidateCommitId": null,
                "packageType": "Windows_NSIS",
                "downloadUrl": "https://releases.invalid/legacy.exe",
                "localPath": installer,
                "sha256": hex::encode(digest),
            }))
            .unwrap(),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_codeagent-updater"))
            .args(["prepare", "--root"])
            .arg(&self.root)
            .env("CODEAGENT3_CONFIG_DIR", &self.root)
            .env("CODEAGENT_RELEASE_PUBLIC_KEY", &self.public_key)
            .env_remove("CODEAGENT_UPDATE_PACKAGE_TYPE")
            .output()
            .unwrap();
        assert!(!task.exists());
        output
    }

    fn stage(&self, installer: &Path) {
        let output = self.prepare(installer);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status = self.install.status_report().unwrap();
        assert_eq!(status["state"], "STAGED");
        assert_eq!(status["candidate_version"], "4.0.0");
        assert_eq!(status["candidate_commit_id"], json!(null));
        assert_eq!(self.install.current().unwrap().as_ref(), Some(&self.old));
    }

    fn assert_rollback(&self) {
        assert_eq!(self.install.status().unwrap().state, Phase::RolledBack);
        assert_eq!(self.install.current().unwrap().as_ref(), Some(&self.old));
        assert_eq!(self.install.previous().unwrap().as_ref(), Some(&self.prior));
        assert!(!self.root.join("updates/staged-installer.exe").exists());
    }
}

#[test]
fn unsigned_windows_pe_is_rejected_before_staging() {
    let binary = Path::new(env!("CARGO_BIN_EXE_codeagent-updater"));
    let fixture = InstallerFixture::new(binary, "healthy");
    let output = fixture.prepare(binary);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Authenticode rejected"));
    assert_eq!(fixture.install.status().unwrap().state, Phase::Failed);
    assert!(!fixture.root.join("updates/staged-installer.exe").exists());
    assert!(!fixture.root.join("installer-started").exists());
    assert_eq!(
        fixture.install.current().unwrap().as_ref(),
        Some(&fixture.old)
    );
}

#[test]
fn elevation_recovery_checks_the_installer_before_rewriting_either_pointer() {
    let executable = Path::new(env!("CARGO_BIN_EXE_codeagent-updater"));
    let fixture = InstallerFixture::new(executable, "healthy");
    let updates = fixture.root.join("updates");
    let checkpoint = serde_json::to_vec(&json!({
        "generation": 7,
        "activation": {
            "candidate": null,
            "previous": fixture.old,
            "prior_rollback": fixture.prior,
            "pointers": {
                "previous": {"build": fixture.old},
                "prior_rollback": {"build": fixture.prior},
            },
        },
    }))
    .unwrap();
    fs::write(updates.join("update-checkpoint.json"), checkpoint).unwrap();
    let candidate = Build::new("4.0.0", &"c".repeat(40)).unwrap();
    fs::write(
        fixture.root.join("current.json"),
        serde_json::to_vec(&candidate).unwrap(),
    )
    .unwrap();
    fs::remove_file(fixture.root.join("previous.json")).unwrap();

    let elevation = updates.join("windows-installer-elevation.json");
    let save_elevation = |uptime_ms, process, boot_identifier: &str| {
        fs::write(
            &elevation,
            serde_json::to_vec(
                &json!({ "uptime_ms": uptime_ms, "boot_identifier": boot_identifier, "process": process }),
            )
            .unwrap(),
        )
        .unwrap();
    };
    let assert_deferred = || {
        assert_eq!(
            fixture.install.activate_pending().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            fixture.install.current().unwrap().as_ref(),
            Some(&candidate)
        );
        assert_eq!(fixture.install.previous().unwrap(), None);
        assert!(elevation.exists());
    };

    let uptime = unsafe { GetTickCount64() };
    save_elevation(u64::MAX, json!(null), &current_boot_identifier());
    assert_deferred();
    assert_eq!(
        fixture
            .install
            .prepare(&[][..], &[0; 64], &[0; 32], None, None)
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );

    let [mut started, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    assert_ne!(
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut started,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        },
        0
    );
    let creation_time = u64::from(started.dwHighDateTime) << 32 | u64::from(started.dwLowDateTime);
    save_elevation(
        uptime,
        json!({"pid": std::process::id(), "creation_time": creation_time}),
        &current_boot_identifier(),
    );
    assert_deferred();

    // A reused process ID belongs to a different process and cannot keep this transaction open.
    save_elevation(
        u64::MAX,
        json!({"pid": std::process::id(), "creation_time": creation_time + 1}),
        "different-boot",
    );
    assert_eq!(
        fixture.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    let status = fixture.install.status().unwrap();
    assert_eq!(
        status.last_failure_reason.as_deref(),
        Some("activation_interrupted_after_state_loss")
    );
    assert_eq!(
        fixture.install.current().unwrap().as_ref(),
        Some(&fixture.old)
    );
    assert_eq!(
        fixture.install.previous().unwrap().as_ref(),
        Some(&fixture.prior)
    );
    assert!(!elevation.exists());
}

#[test]
#[ignore = "requires a signed requireAdministrator fixture and a tester at a Windows desktop"]
fn windows_installer_requires_user_consent() {
    let ordinary = PathBuf::from(env::var_os("CODEAGENT_TEST_AUTHENTICODE_INSTALLER").unwrap());
    let elevated = PathBuf::from(env::var_os("CODEAGENT_TEST_ELEVATED_INSTALLER").unwrap());
    let consent = env::var("CODEAGENT_TEST_WINDOWS_CONSENT").unwrap();
    assert!(matches!(consent.as_str(), "Accept" | "Cancel"));
    let probe = Command::new(&elevated)
        .arg("--health-check")
        .status()
        .expect_err("run the test from a non-elevated terminal with UAC enabled");
    assert_eq!(probe.raw_os_error(), Some(ERROR_ELEVATION_REQUIRED as i32));

    let fixture = InstallerFixture::new(&ordinary, "healthy");
    fs::copy(&ordinary, fixture.root.join("fixture-health.exe")).unwrap();
    fixture.stage(&elevated);
    let outcome = fixture.install.activate_pending().unwrap();
    assert!(
        !fixture
            .root
            .join("updates/windows-installer-elevation.json")
            .exists()
    );
    if consent == "Accept" {
        assert_eq!(outcome, ActivationOutcome::Committed);
        assert_eq!(fixture.install.current().unwrap().unwrap().version, "4.0.0");
        assert_eq!(
            fixture.install.previous().unwrap().as_ref(),
            Some(&fixture.old)
        );
        assert!(fixture.root.join("installer-started").exists());
    } else {
        assert_eq!(outcome, ActivationOutcome::RolledBack);
        fixture.assert_rollback();
        assert_eq!(
            fixture
                .install
                .status()
                .unwrap()
                .last_failure_reason
                .as_deref(),
            Some("windows_installer_elevation_cancelled")
        );
        assert!(!fixture.root.join("installer-started").exists());
    }
}

#[test]
#[ignore = "needs the native Windows CI Authenticode test certificate and signed fixture"]
fn signed_windows_installer_commits_or_restores_the_previous_release() {
    let binary = PathBuf::from(env::var_os("CODEAGENT_TEST_AUTHENTICODE_INSTALLER").unwrap());
    let success = InstallerFixture::new(&binary, "healthy");
    success.stage(&binary);
    assert_eq!(
        success.install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    assert_eq!(success.install.status().unwrap().state, Phase::Committed);
    assert_eq!(success.install.current().unwrap().unwrap().version, "4.0.0");
    assert_eq!(
        success.install.previous().unwrap().as_ref(),
        Some(&success.old)
    );
    assert!(!success.root.join("updates/staged-installer.exe").exists());

    let unhealthy = InstallerFixture::new(&binary, "unhealthy");
    unhealthy.stage(&binary);
    assert_eq!(
        unhealthy.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert!(unhealthy.root.join("installer-started").exists());
    unhealthy.assert_rollback();

    let tampered = InstallerFixture::new(&binary, "healthy");
    tampered.stage(&binary);
    OpenOptions::new()
        .append(true)
        .open(tampered.root.join("updates/staged-installer.exe"))
        .unwrap()
        .write_all(b"tampered")
        .unwrap();
    assert_eq!(
        tampered.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert!(!tampered.root.join("installer-started").exists());
    tampered.assert_rollback();

    // 托管启动器无法启动只含 codeagent-core.exe 的旧布局，安装器运行后仍需回滚。
    let legacy = InstallerFixture::new(&binary, "legacy-layout");
    legacy.stage(&binary);
    assert_eq!(
        legacy.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert!(legacy.root.join("installer-started").exists());
    legacy.assert_rollback();
}

#[test]
#[ignore = "needs the native Windows CI Authenticode test certificate and signed fixture"]
fn interrupted_windows_launcher_reaps_the_installer_and_restores_both_pointers() {
    let binary = PathBuf::from(env::var_os("CODEAGENT_TEST_AUTHENTICODE_INSTALLER").unwrap());
    let fixture = InstallerFixture::new(&binary, "pause");
    fixture.stage(&binary);
    let mut launcher = Command::new(env!("CARGO_BIN_EXE_codeagent-launcher"))
        .arg("--root")
        .arg(&fixture.root)
        .spawn()
        .unwrap();
    let started = Instant::now();
    let pid = loop {
        if let Ok(pid) = fs::read_to_string(fixture.root.join("installer-started"))
            && let Ok(pid) = pid.parse::<u32>()
        {
            break pid;
        }
        assert!(launcher.try_wait().unwrap().is_none());
        if started.elapsed() > Duration::from_secs(30) {
            let _ = launcher.kill();
            let _ = launcher.wait();
            panic!("test installer did not finish writing its pointer");
        }
        thread::sleep(Duration::from_millis(25));
    };
    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!raw.is_null());
    let installer = unsafe { OwnedHandle::from_raw_handle(raw) };
    launcher.kill().unwrap();
    launcher.wait().unwrap();
    assert_eq!(
        unsafe { WaitForSingleObject(installer.as_raw_handle(), 5_000) },
        WAIT_OBJECT_0
    );
    assert_eq!(
        fixture.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    fixture.assert_rollback();
}
