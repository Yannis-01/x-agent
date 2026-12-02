use super::{build, signed_archive, signing_key, update_lease};
use codeagent_plugin_updates_and_operations::release_install::{
    Build, Phase, ReleaseInstall, ReleaseSelection, UpdateTask, native_package_type,
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    work: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
    task: PathBuf,
    install: ReleaseInstall,
}

impl Fixture {
    fn new() -> Self {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("install");
        let config = work.path().join("config");
        let updates = config.join("updates");
        fs::create_dir_all(&updates).unwrap();
        let install = ReleaseInstall::open(&root).unwrap();
        fs::write(
            root.join("release-public-key.hex"),
            hex::encode(signing_key().verifying_key().to_bytes()),
        )
        .unwrap();
        let task = updates.join("update-task.json");
        Self {
            work,
            root,
            config,
            task,
            install,
        }
    }

    fn command(&self) -> Command {
        self.command_for(&self.root)
    }

    fn command_for(&self, root: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-updater"));
        command
            .args(["prepare", "--root"])
            .arg(root)
            .env("CODEAGENT3_CONFIG_DIR", &self.config)
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE")
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST")
            .env_remove("CODEAGENT_UPDATE_PACKAGE_TYPE");
        command
    }

    fn write(&self, task: &Value) {
        fs::write(&self.task, serde_json::to_vec(task).unwrap()).unwrap();
    }

    fn public_status(&self) -> Value {
        serde_json::from_slice(&fs::read(self.config.join("updates/update-state.json")).unwrap())
            .unwrap()
    }

    #[cfg(unix)]
    fn launch(&self) {
        expect_exit(
            Command::new(env!("CARGO_BIN_EXE_codeagent-launcher"))
                .arg("--root")
                .arg(&self.root)
                .env_remove("CODEAGENT3_CONFIG_DIR")
                .output()
                .unwrap(),
            0,
        );
    }

    #[cfg(unix)]
    fn prepare_local(&self, current: &Build, candidate: &Build, server: &[u8]) {
        let (zip, signature) = signed_archive(candidate, server, None);
        let archive = self.work.path().join("candidate.zip");
        fs::write(&archive, zip).unwrap();
        fs::write(self.work.path().join("candidate.zip.sig"), signature).unwrap();
        let mut request = task(
            candidate,
            "http://127.0.0.1:1/candidate.zip",
            Some(&archive),
            None,
        );
        request["currentVersion"] = json!(current.version);
        request["currentCommitId"] = json!(current.commit_id);
        self.write(&request);
        expect_exit(self.command().output().unwrap(), 0);
    }
}

fn task(candidate: &Build, url: &str, local: Option<&Path>, digest: Option<String>) -> Value {
    json!({
        "currentVersion": "3.0.0",
        "currentCommitId": "aaaaaaa",
        "currentBuildTime": "2026-11-20T10:00:00Z",
        "candidateVersion": candidate.version,
        "candidateCommitId": &candidate.commit_id[..7],
        "candidateBuildTime": "2026-11-24T08:00:00Z",
        "packageType": native_package_type(),
        "downloadUrl": url,
        "sha256": digest,
        "localPath": local,
    })
}

fn expect_exit(output: Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn prepares_a_predownloaded_legacy_task_once_and_respects_its_execution_lock() {
    let fixture = Fixture::new();
    let candidate = build("3.0.1", 'b');
    let (zip, signature) = signed_archive(&candidate, b"legacy fixture", None);
    let archive = fixture.work.path().join("product.zip");
    let signature_path = fixture.work.path().join("product.zip.sig");
    fs::write(&archive, &zip).unwrap();
    fs::write(&signature_path, signature).unwrap();
    fixture.write(&task(
        &candidate,
        "http://127.0.0.1:1/product.zip?scope=archive",
        Some(&archive),
        Some(hex::encode(Sha256::digest(&zip))),
    ));

    let lock = fixture.config.join("updates/update.lock");
    let executable = std::env::current_exe().unwrap();
    let process = executable.file_name().unwrap().to_str().unwrap();
    fs::write(&lock, update_lease(std::process::id(), process, 0, "0.1.0")).unwrap();
    expect_exit(fixture.command().output().unwrap(), 1);
    assert!(fixture.task.is_file());
    assert_eq!(fixture.install.status().unwrap().state, Phase::Idle);
    fs::remove_file(lock).unwrap();

    expect_exit(
        fixture
            .command()
            .env("CODEAGENT_RELEASE_PUBLIC_KEY", "0".repeat(64))
            .output()
            .unwrap(),
        0,
    );
    assert!(!fixture.task.exists());
    let journal: Value =
        serde_json::from_slice(&fs::read(fixture.root.join("updates/update-state.json")).unwrap())
            .unwrap();
    assert_eq!(journal["candidate_commit_id"], candidate.commit_id);
    assert_eq!(fixture.public_status(), journal);
    assert_eq!(fixture.install.status().unwrap().candidate, Some(candidate));
    assert!(fixture.install.current().unwrap().is_none());
    assert_eq!(fs::read(&archive).unwrap(), zip);
    assert_eq!(fs::read(&signature_path).unwrap(), signature);
    expect_exit(fixture.command().output().unwrap(), 1);
    assert_eq!(fixture.install.status().unwrap().state, Phase::Staged);
}

#[cfg(unix)]
#[test]
fn separate_configuration_follows_restart_and_accepts_only_the_terminal_reset() {
    let fixture = Fixture::new();
    let old = build("3.0.0", 'a');
    let newer = build("3.0.1", 'b');
    let unhealthy = build("3.0.2", 'c');
    super::stage_with_time(
        &fixture.install,
        &old,
        b"#!/bin/sh\nexit 0\n",
        Some("2026-11-20T10:00:00Z"),
    );
    fixture.launch();
    fixture.prepare_local(&old, &newer, b"#!/bin/sh\nexit 0\n");
    let staged = fixture.public_status();
    assert_eq!(staged["state"], "STAGED");
    assert_eq!(staged["candidate_commit_id"], newer.commit_id);
    assert_eq!(staged["candidate_build_time"], "2026-11-24T08:00:00Z");
    assert_eq!(staged["confirmed_build_time"], "2026-11-20T10:00:00Z");
    assert!(
        Path::new(staged["staging_path"].as_str().unwrap())
            .starts_with(fixture.root.canonicalize().unwrap())
    );

    // The primary transaction can complete while the separate config directory is unavailable.
    let hidden = fixture.work.path().join("config-unavailable");
    fs::rename(&fixture.config, &hidden).unwrap();
    fixture.launch();
    assert_eq!(fixture.install.current().unwrap().as_ref(), Some(&newer));
    fs::rename(hidden, &fixture.config).unwrap();
    assert_eq!(fixture.public_status(), staged);
    fixture.launch();
    assert_eq!(fixture.public_status()["state"], "COMMITTED");
    assert_eq!(
        fixture.public_status()["confirmed_commit_id"],
        newer.commit_id
    );
    assert_eq!(
        fixture.public_status()["confirmed_build_time"],
        "2026-11-24T08:00:00Z"
    );
    assert_eq!(
        fixture.public_status()["previous_build_time"],
        "2026-11-20T10:00:00Z"
    );

    fixture.prepare_local(&newer, &unhealthy, b"#!/bin/sh\nexit 1\n");
    fixture.launch();
    let rolled_back = fixture.public_status();
    assert_eq!(rolled_back["state"], "ROLLED_BACK");
    assert_eq!(rolled_back["failure_count"], 1);
    let status_path = fixture.config.join("updates/update-state.json");
    let mut acknowledgment = json!({
        "state": "IDLE",
        "failure_count": rolled_back["failure_count"],
        "generation": rolled_back["generation"].as_u64().unwrap() + 1,
    });
    fs::write(&status_path, serde_json::to_vec(&acknowledgment).unwrap()).unwrap();
    assert_eq!(fixture.install.status().unwrap().state, Phase::RolledBack);

    acknowledgment["generation"] = rolled_back["generation"].clone();
    acknowledgment["failure_count"] = json!(0);
    fs::write(&status_path, serde_json::to_vec(&acknowledgment).unwrap()).unwrap();
    assert_eq!(fixture.install.status().unwrap().state, Phase::RolledBack);

    acknowledgment["failure_count"] = rolled_back["failure_count"].clone();
    acknowledgment["confirmed_commit_id"] = json!("f".repeat(40));
    fs::write(&status_path, serde_json::to_vec(&acknowledgment).unwrap()).unwrap();
    assert_eq!(fixture.install.status().unwrap().state, Phase::Idle);
    fixture.launch();
    let state = fixture.install.status().unwrap();
    assert_eq!(state.state, Phase::Idle);
    assert_eq!(state.failure_count, 1);
    assert_eq!(
        state.generation,
        rolled_back["generation"].as_u64().unwrap()
    );
    assert!(state.candidate.is_none());
    assert_eq!(state.confirmed, Some(newer.clone()));
    assert_eq!(
        fixture.public_status()["confirmed_commit_id"],
        newer.commit_id
    );
    assert_eq!(fixture.public_status()["state"], "IDLE");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn shared_legacy_state_has_one_owner_and_uninstall_releases_it() {
    let fixture = Fixture::new();
    let owner = fixture.work.path().join("owner");
    let previous = build("3.0.0", 'a');
    let healthy = b"#!/bin/sh\nexit 0\n";
    let (installed, install_signature) = super::signed_archive_with_tools(
        &previous,
        healthy,
        None,
        &["codeagent-launcher", "codeagent-updater"],
    );
    ReleaseInstall::install(
        &owner,
        installed.as_slice(),
        &install_signature,
        &signing_key().verifying_key().to_bytes(),
        None,
    )
    .unwrap();
    let user_file = fixture.config.join("user-settings.json");
    fs::write(&user_file, b"user-owned data").unwrap();

    let candidate = build("3.0.1", 'b');
    let (zip, signature) = signed_archive(&candidate, healthy, None);
    let archive = fixture.work.path().join("candidate.zip");
    fs::write(&archive, zip).unwrap();
    fs::write(fixture.work.path().join("candidate.zip.sig"), signature).unwrap();
    let request = task(
        &candidate,
        "http://127.0.0.1:1/candidate.zip",
        Some(&archive),
        None,
    );
    fixture.write(&request);
    expect_exit(fixture.command_for(&owner).output().unwrap(), 0);
    let owner_state = fixture.public_status();
    assert_eq!(owner_state["confirmed_version"], previous.version);

    fixture.write(&request);
    expect_exit(fixture.command().output().unwrap(), 1);
    assert!(fixture.task.is_file());
    assert_eq!(fixture.public_status(), owner_state);
    assert_eq!(fixture.install.status().unwrap().state, Phase::Idle);

    assert_eq!(
        ReleaseInstall::uninstall(&owner).unwrap(),
        super::UninstallOutcome::Removed
    );
    assert!(!fixture.config.join("updates/update-state.json").exists());
    assert_eq!(fs::read(user_file).unwrap(), b"user-owned data");
    expect_exit(fixture.command().output().unwrap(), 0);
    assert_eq!(
        fixture.public_status()["candidate_commit_id"],
        candidate.commit_id
    );
    assert_eq!(fixture.install.status().unwrap().candidate, Some(candidate));
}

#[test]
fn legacy_task_downloads_a_presigned_release_using_its_catalog_signature() {
    catalog_download("zip", |candidate| {
        signed_archive(candidate, b"downloaded legacy fixture", None)
    });
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn legacy_task_downloads_a_presigned_tar_release_using_its_catalog_signature() {
    catalog_download("tar.zst", |candidate| {
        super::tar_archive::signed_tar(candidate, b"downloaded tar fixture")
    });
}

fn catalog_download(extension: &str, bundle: impl FnOnce(&Build) -> (Vec<u8>, [u8; 64])) {
    let fixture = Fixture::new();
    let candidate = build("3.0.1", 'b');
    let (archive, signature) = bundle(&candidate);
    let digest = hex::encode(Sha256::digest(&archive));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let archive_request = format!("/product.{extension}?scope=archive");
    let signature_request = format!("/product.{extension}.sig?scope=signature");
    let archive_url = format!("{base}{archive_request}");
    let signature_url = format!("{base}{signature_request}");
    let offer = serde_json::to_vec(&json!({
        "data": archive_url, "signatureUrl": signature_url,
        "packageVersion": candidate.version, "commitId": candidate.commit_id,
        "packageType": native_package_type(),
    }))
    .unwrap();
    fixture.write(&task(&candidate, &archive_url, None, Some(digest)));
    let catalog = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut requests = Vec::new();
        while requests.len() < 3 && Instant::now() < deadline {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request = line.split_ascii_whitespace().nth(1).unwrap().to_owned();
            while {
                line.clear();
                reader.read_line(&mut line).unwrap() > 0 && line != "\r\n"
            } {}
            let body = match request.as_str() {
                path if path == archive_request => archive.as_slice(),
                path if path == signature_request => signature.as_slice(),
                path if path.starts_with("/force?") => offer.as_slice(),
                _ => panic!("unexpected request: {request}"),
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
            requests.push(request);
        }
        assert_eq!(requests.len(), 3, "{requests:?}");
    });
    let result = fixture
        .command()
        .env(
            "ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE",
            format!("{base}/force"),
        )
        .output()
        .unwrap();
    expect_exit(result, 0);
    catalog.join().unwrap();
    assert!(!fixture.task.exists());
    assert_eq!(fixture.install.status().unwrap().candidate, Some(candidate));
    assert_eq!(
        fs::read_dir(fixture.root.join("updates/downloads"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn legacy_task_rejects_a_bad_signature_and_fails_the_attempt() {
    let fixture = Fixture::new();
    let candidate = build("3.0.1", 'b');
    let (zip, _) = signed_archive(&candidate, b"legacy fixture", None);
    let archive = fixture.work.path().join("product.zip");
    fs::write(&archive, zip).unwrap();
    fs::write(fixture.work.path().join("product.zip.sig"), [0; 64]).unwrap();
    fixture.write(&task(
        &candidate,
        "http://127.0.0.1:1/product.zip",
        Some(&archive),
        None,
    ));
    expect_exit(fixture.command().output().unwrap(), 1);
    assert!(!fixture.task.exists());
    assert_eq!(fixture.install.status().unwrap().state, Phase::Failed);
    assert_eq!(fixture.public_status()["state"], "FAILED");
    assert_eq!(
        fs::read_dir(fixture.root.join("versions")).unwrap().count(),
        0
    );
}

#[cfg(unix)]
#[test]
fn legacy_same_build_exits_before_network_or_trust_changes() {
    let fixture = Fixture::new();
    let current = build("3.0.0", 'a');
    super::stage(&fixture.install, &current, b"#!/bin/sh\nexit 0\n");
    assert_eq!(
        fixture.install.activate_pending().unwrap(),
        super::ActivationOutcome::Committed
    );
    fixture.write(&task(
        &current,
        "http://127.0.0.1:1/product.zip?scope=archive",
        None,
        None,
    ));
    expect_exit(fixture.command().output().unwrap(), 3);
    assert!(!fixture.task.exists());
    assert_eq!(fixture.install.status().unwrap().state, Phase::Idle);
    assert_eq!(fixture.install.status().unwrap().failure_count, 0);
    assert_eq!(fixture.install.current().unwrap(), Some(current));
}

#[test]
fn bare_legacy_prepare_discovers_the_default_home_installation() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".cac");
    let install = ReleaseInstall::open(&root).unwrap();
    fs::write(
        root.join("release-public-key.hex"),
        hex::encode(signing_key().verifying_key().to_bytes()),
    )
    .unwrap();
    let candidate = build("3.0.1", 'b');
    let (zip, signature) = signed_archive(&candidate, b"home fixture", None);
    let archive = home.path().join("product.zip");
    fs::write(&archive, zip).unwrap();
    fs::write(home.path().join("product.zip.sig"), signature).unwrap();
    let task_path = root.join("updates/update-task.json");
    fs::write(
        &task_path,
        serde_json::to_vec(&task(
            &candidate,
            "http://127.0.0.1:1/product.zip",
            Some(&archive),
            None,
        ))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-updater"))
        .arg("prepare")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("LOCALAPPDATA")
        .env_remove("CODEAGENT_RELEASE_ROOT")
        .env_remove("CLI_INSTALL_DIR")
        .env_remove("CODEAGENT3_CONFIG_DIR")
        .env_remove("CODEAGENT_UPDATE_PACKAGE_TYPE")
        .output()
        .unwrap();
    expect_exit(output, 0);
    assert!(!task_path.exists());
    assert_eq!(install.status().unwrap().candidate, Some(candidate));
}

#[test]
fn managed_subprocess_does_not_accept_a_key_supplied_by_the_handoff() {
    let fixture = Fixture::new();
    let downloads = fixture
        .root
        .canonicalize()
        .unwrap()
        .join("updates/downloads");
    fs::create_dir(&downloads).unwrap();
    let candidate = build("3.0.1", 'b');
    let (zip, _) = signed_archive(&candidate, b"foreign signer", None);
    let key = SigningKey::from_bytes(&[0x99; 32]);
    let digest = Sha256::digest(&zip);
    let mut message = b"codeagent.release-zip.v1\0".to_vec();
    message.extend_from_slice(&digest);
    let archive = downloads.join("foreign.zip");
    fs::write(&archive, zip).unwrap();
    let task_path = downloads.join("worker.json");
    fs::write(
        &task_path,
        serde_json::to_vec(&UpdateTask {
            generation: 1,
            local_path: archive,
            signature: hex::encode(key.sign(&message).to_bytes()),
            public_key: hex::encode(key.verifying_key().to_bytes()),
            sha256: hex::encode(digest),
            target: ReleaseSelection {
                candidate_version: candidate.version,
                candidate_commit_id: Some(candidate.commit_id),
            },
        })
        .unwrap(),
    )
    .unwrap();
    let mut state = serde_json::to_value(fixture.install.status().unwrap()).unwrap();
    state["state"] = json!("DOWNLOADING");
    state["generation"] = json!(1);
    fs::write(
        fixture.root.join("updates/update-state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    fs::write(
        fixture.root.join("updates/update-checkpoint.json"),
        br#"{"generation":1,"activation":null}"#,
    )
    .unwrap();
    expect_exit(
        fixture
            .command()
            .arg("--task")
            .arg(&task_path)
            .output()
            .unwrap(),
        6,
    );
    assert!(!task_path.exists());
    assert_eq!(fixture.install.status().unwrap().state, Phase::Downloading);
    assert!(fixture.install.status().unwrap().candidate.is_none());
}
