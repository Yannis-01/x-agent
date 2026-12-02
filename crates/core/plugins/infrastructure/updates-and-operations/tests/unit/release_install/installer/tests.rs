use super::*;
use crate::release_install::{Build, MARKER, execution_lock::UpdateLock};
use std::{fs, os::unix::fs::PermissionsExt};

fn write_build(install: &ReleaseInstall, version: &str, commit: &str, healthy: bool) -> Build {
    let build = Build::installed(version, commit).unwrap();
    let folder = install.version_dir(&build);
    fs::create_dir_all(folder.join("bin")).unwrap();
    let server = folder.join("bin/codeagent-core");
    fs::write(
        &server,
        if healthy {
            b"#!/bin/sh\nexit 0\n"
        } else {
            b"#!/bin/sh\nexit 9\n"
        },
    )
    .unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(folder.join(MARKER), b"ok").unwrap();
    build
}

fn install_fixture(
    root: &Path,
    flat: bool,
) -> (
    ReleaseInstall,
    UpdateLock,
    Status,
    VersionPointer,
    VersionPointer,
) {
    let install = ReleaseInstall::open(root).unwrap();
    let update = install.update_lock().unwrap();
    if flat {
        install.initialize_journal().unwrap();
    }
    let current = VersionPointer::existing(write_build(&install, "3.0.0", "aaaaaaa", true));
    let previous = VersionPointer::existing(write_build(&install, "2.0.0", "bbbbbbb", true));
    install
        .write_pointer("current.json", Some(&current))
        .unwrap();
    install
        .write_pointer("previous.json", Some(&previous))
        .unwrap();
    let mut state = install.status().unwrap();
    install.begin_attempt(&mut state).unwrap();
    for phase in [
        Phase::Prechecking,
        Phase::Downloading,
        Phase::VerifyingArtifact,
        Phase::VerifyingPayload,
    ] {
        install.advance(&mut state, phase).unwrap();
    }
    state.installer = Some(InstallerCandidate {
        target: ReleaseSelection::new("4.0.0".into(), None).unwrap(),
        sha256: "11".repeat(32),
        kind: InstallerKind::Windows,
        signature: Some("00".repeat(64)),
        build_time: None,
    });
    install.advance(&mut state, Phase::Staged).unwrap();
    (install, update, state, current, previous)
}

#[test]
fn installer_target_without_commit_survives_reload_but_cannot_commit() {
    for flat in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let (install, _update, _, old, prior) = install_fixture(temporary.path(), flat);
        let mut state = install.status().unwrap();
        assert_eq!(state.staged_version(), Some("4.0.0"));
        assert!(state.candidate.is_none());
        assert_eq!(install.current().unwrap(), Some(old.build.clone()));
        let target = write_build(&install, "4.0.0", "ccccccc", true);
        let result = install
            .activate_installer_with(&mut state, |path, root, digest| {
                assert_eq!(path, install.installer_path(InstallerKind::Windows));
                assert_eq!(root, install.root());
                assert_eq!(digest, &[0x11; 32]);
                assert!(install.activation_unresolved().unwrap());
                install.write_pointer(
                    "current.json",
                    Some(&VersionPointer::existing(target.clone())),
                )
            })
            .unwrap();
        assert_eq!(result, ActivationOutcome::RolledBack);
        let state = install.status().unwrap();
        assert_eq!(state.state, Phase::RolledBack);
        assert_eq!(state.confirmed, Some(old.build.clone()));
        assert_eq!(install.current().unwrap(), Some(old.build));
        assert_eq!(install.previous().unwrap(), Some(prior.build));
    }
}

#[test]
fn mismatching_or_unhealthy_installed_build_restores_both_pointers() {
    for target in ["4.0.0", "9.0.0"] {
        let temporary = tempfile::tempdir().unwrap();
        let (install, _update, mut state, old, prior) = install_fixture(temporary.path(), true);
        let outcome = install
            .activate_installer_with(&mut state, |_, _, _| {
                let failed =
                    VersionPointer::existing(write_build(&install, target, "ccccccc", false));
                install.write_pointer("previous.json", None)?;
                install.write_pointer("current.json", Some(&failed))
            })
            .unwrap();
        assert_eq!(outcome, ActivationOutcome::RolledBack);
        assert_eq!(install.status().unwrap().state, Phase::RolledBack);
        assert_eq!(install.current().unwrap(), Some(old.build));
        assert_eq!(install.previous().unwrap(), Some(prior.build));
        assert!(!install.activation_unresolved().unwrap());
    }
}

#[test]
fn installer_checkpoint_restores_pointers_even_when_public_journal_is_lost() {
    let temporary = tempfile::tempdir().unwrap();
    let (install, _update, mut state, old, prior) = install_fixture(temporary.path(), true);
    let (rollback, prior_rollback) = install.activation_pointers(&mut state).unwrap();
    install.advance(&mut state, Phase::WaitingForExit).unwrap();
    install.advance(&mut state, Phase::Installing).unwrap();
    install
        .record_activation(&state, rollback.as_ref(), prior_rollback.as_ref())
        .unwrap();
    install.advance(&mut state, Phase::Switching).unwrap();
    let new = VersionPointer::existing(write_build(&install, "4.0.0", "ccccccc", true));
    install.write_pointer("current.json", Some(&new)).unwrap();
    install.write_pointer("previous.json", None).unwrap();
    fs::write(install.updates.join("update-state.json"), b"corrupt").unwrap();
    let (recovered, restored) = install.recover_state().unwrap();
    assert!(restored);
    assert_eq!(recovered.generation, state.generation);
    assert_eq!(install.current().unwrap(), Some(old.build));
    assert_eq!(install.previous().unwrap(), Some(prior.build));
    assert!(!install.activation_unresolved().unwrap());
}
