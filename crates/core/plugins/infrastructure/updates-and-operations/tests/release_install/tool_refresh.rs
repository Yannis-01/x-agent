use super::{
    ActivationOutcome, Build, Phase, ReleaseInstall, build, signed_archive,
    signed_archive_with_tools, signing_key, stage,
};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

const TOOLS: [&str; 2] = ["codeagent-launcher", "codeagent-updater"];
const OLD: &[u8] = b"#!/bin/sh\n[ \"$1\" != '--validate-release-versions' ]\n";
const HEALTHY: &[u8] = b"#!/bin/sh\nexit 0\n# new tool\n";
const UNHEALTHY: &[u8] = b"#!/bin/sh\n[ \"$1\" = '--validate-release-versions' ]\n";

struct Fixture {
    work: tempfile::TempDir,
    install: ReleaseInstall,
    original: Build,
    current: Build,
    candidate: Build,
    root: PathBuf,
    key: [u8; 32],
}

impl Fixture {
    fn new() -> Self {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("release");
        let original = build("0.1.0", 'a');
        let current = build("0.1.1", 'b');
        let candidate = build("1.2605.04.01", 'c');
        let key = signing_key().verifying_key().to_bytes();
        let (zip, signature) = signed_archive_with_tools(&original, OLD, None, &TOOLS);
        ReleaseInstall::install(&root, zip.as_slice(), &signature, &key, None).unwrap();
        let install = ReleaseInstall::open_managed(&root).unwrap();
        stage(&install, &current, OLD);
        assert_eq!(
            install.activate_pending().unwrap(),
            ActivationOutcome::Committed
        );
        Self {
            work,
            install,
            original,
            current,
            candidate,
            root,
            key,
        }
    }

    fn refresh(&self, zip: &[u8], signature: &[u8; 64], key: &[u8; 32]) -> Output {
        let archive = self.work.path().join("release.zip");
        let signature_file = self.work.path().join("release.zip.sig");
        fs::write(&archive, zip).unwrap();
        fs::write(&signature_file, signature).unwrap();
        Command::new(env!("CARGO_BIN_EXE_codeagent-updater"))
            .args(["prepare", "--refresh-tools", "--root"])
            .arg(&self.root)
            .arg("--archive")
            .arg(archive)
            .arg("--signature")
            .arg(signature_file)
            .arg("--public-key")
            .arg(hex::encode(key))
            .output()
            .unwrap()
    }

    fn assert_tool(&self, name: &str, content: &[u8]) {
        assert_eq!(fs::read(self.root.join("bin").join(name)).unwrap(), content);
    }

    fn assert_tools(&self, content: &[u8]) {
        for tool in TOOLS {
            self.assert_tool(tool, content);
        }
    }

    fn assert_pointers(&self) {
        assert_eq!(
            self.install.current().unwrap().as_ref(),
            Some(&self.current)
        );
        assert_eq!(
            self.install.previous().unwrap().as_ref(),
            Some(&self.original)
        );
    }
}

fn failed(output: Output, message: &str) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.contains(message), "{error}");
}

#[test]
fn signed_tool_refresh_preserves_installed_state_and_stages_the_calendar_release_once() {
    let fixture = Fixture::new();
    let data = fixture.work.path().join("external data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("session"), b"preserve me").unwrap();
    fixture
        .install
        .lock_service_binding()
        .unwrap()
        .bind(&data)
        .unwrap();
    let pin = fixture.root.join("release-public-key.hex");
    let trusted = fs::read(&pin).unwrap();
    let (zip, signature) = signed_archive_with_tools(&fixture.candidate, HEALTHY, None, &TOOLS);
    for _ in 0..2 {
        let output = fixture.refresh(&zip, &signature, &fixture.key);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let state = fixture.install.status().unwrap();
        assert_eq!(state.state, Phase::Staged);
        assert_eq!(state.candidate.as_ref(), Some(&fixture.candidate));
        assert_eq!(state.generation, 3);
        fixture.assert_tools(HEALTHY);
        fixture.assert_pointers();
    }
    assert_eq!(
        fixture.install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    assert_eq!(
        fixture.install.current().unwrap().as_ref(),
        Some(&fixture.candidate)
    );
    assert_eq!(
        fixture.install.previous().unwrap().as_ref(),
        Some(&fixture.current)
    );
    assert_eq!(fs::read(pin).unwrap(), trusted);
    assert_eq!(fs::read(data.join("session")).unwrap(), b"preserve me");
    assert_eq!(
        fixture
            .install
            .lock_service_binding()
            .unwrap()
            .data_directory()
            .unwrap()
            .as_deref(),
        Some(data.as_path())
    );
    assert_eq!(
        fixture
            .refresh(&zip, &signature, &fixture.key)
            .status
            .code(),
        Some(3)
    );
    assert_eq!(fixture.install.status().unwrap().generation, 3);
}

#[test]
fn tool_refresh_rejects_an_untrusted_or_incomplete_archive_a_running_launcher_and_another_stage() {
    let fixture = Fixture::new();
    let (zip, signature) = signed_archive_with_tools(&fixture.candidate, HEALTHY, None, &TOOLS);
    failed(
        fixture.refresh(&zip, &signature, &[0; 32]),
        "installed release key",
    );
    let mut broken = signature;
    broken[0] ^= 1;
    failed(fixture.refresh(&zip, &broken, &fixture.key), "signature");
    let (three_bins, local_signature) = signed_archive(&fixture.candidate, HEALTHY, None);
    failed(
        fixture.refresh(&three_bins, &local_signature, &fixture.key),
        "launcher and updater",
    );

    let (bad_tools, local_signature) =
        signed_archive_with_tools(&fixture.candidate, b"not executable", None, &TOOLS);
    let result = fixture.refresh(&bad_tools, &local_signature, &fixture.key);
    assert_eq!(result.status.code(), Some(1));
    fixture.assert_tools(OLD);
    fixture.assert_pointers();
    assert_eq!(fixture.install.status().unwrap().generation, 2);

    let launcher = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(fixture.root.join("updates/launcher.lock"))
        .unwrap();
    launcher.try_lock().unwrap();
    assert_eq!(
        fixture
            .refresh(&zip, &signature, &fixture.key)
            .status
            .code(),
        Some(1)
    );
    launcher.unlock().unwrap();
    drop(launcher);
    assert_eq!(fixture.install.status().unwrap().state, Phase::Committed);
    fixture.assert_tools(OLD);
    fixture.assert_pointers();

    let other = build("0.1.2", 'd');
    stage(&fixture.install, &other, HEALTHY);
    failed(
        fixture.refresh(&zip, &signature, &fixture.key),
        "different update is already staged",
    );
    assert_eq!(fixture.install.status().unwrap().candidate, Some(other));
    fixture.assert_tools(OLD);
    fixture.assert_pointers();
}

#[test]
fn incomplete_tool_refresh_can_be_retried_and_an_unhealthy_candidate_restores_both_pointers() {
    let fixture = Fixture::new();
    // The launcher was published before the updater and the product was not yet staged.
    fs::write(fixture.root.join("bin").join(TOOLS[0]), UNHEALTHY).unwrap();
    fixture.assert_tool(TOOLS[1], OLD);
    assert_eq!(fixture.install.status().unwrap().state, Phase::Committed);
    fixture.assert_pointers();

    let (zip, signature) = signed_archive_with_tools(&fixture.candidate, UNHEALTHY, None, &TOOLS);
    let output = fixture.refresh(&zip, &signature, &fixture.key);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fixture.assert_tools(UNHEALTHY);
    fixture.assert_pointers();
    assert_eq!(
        fixture.install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    fixture.assert_pointers();
    fixture.assert_tools(UNHEALTHY);
    assert_eq!(fixture.install.status().unwrap().state, Phase::RolledBack);
    assert_eq!(
        fixture.install.launch(&["--test-start"], || false).unwrap(),
        0
    );
}

#[test]
fn signed_older_tools_cannot_replace_helpers_that_support_the_installed_release() {
    let fixture = Fixture::new();
    let (zip, signature) = signed_archive_with_tools(&fixture.candidate, HEALTHY, None, &TOOLS);
    assert!(
        fixture
            .refresh(&zip, &signature, &fixture.key)
            .status
            .success()
    );
    assert_eq!(
        fixture.install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );

    let (older, signature) = signed_archive_with_tools(&fixture.original, OLD, None, &TOOLS);
    failed(
        fixture.refresh(&older, &signature, &fixture.key),
        "tool version validation",
    );
    fixture.assert_tools(HEALTHY);
    assert_eq!(
        fixture.install.current().unwrap().as_ref(),
        Some(&fixture.candidate)
    );
    assert_eq!(
        fixture.install.previous().unwrap().as_ref(),
        Some(&fixture.current)
    );
    let state = fixture.install.status().unwrap();
    assert_eq!(state.state, Phase::Committed);
    assert_eq!(state.generation, 3);
}
