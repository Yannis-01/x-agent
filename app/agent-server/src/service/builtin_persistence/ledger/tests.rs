//! 固定停用状态、原确认回执和本机文件的信任边界。

use super::*;
use crate::service::status_file::write_private_file;
use files::WITNESS_NAME;
use std::fs;

fn proof(revision: u64, digest: char) -> MaintenanceProof {
    MaintenanceProof {
        revision,
        digest: digest.to_string().repeat(64),
    }
}

#[test]
fn an_existing_v1_sqlite_preview_keeps_its_original_wire_and_token() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = Ledger::new(&directory.path().canonicalize().unwrap());
    let proof = proof(2, 'a');
    let token = "2".repeat(64);
    let token_digest = digest(token.as_bytes());
    let payload = format!(
        r#"{{"version":1,"entries":[],"pending":{{"commitment":{{"action":"disable","request_id":"old-id","expected_revision":0,"proof":{{"revision":2,"digest":"{}"}},"token_digest":"{token_digest}"}},"issued_at":100,"expires_at":160}}}}"#,
        proof.digest,
    );
    let raw = format!(
        r#"{{"payload":{payload},"sha256":"{}"}}"#,
        digest(payload.as_bytes())
    );
    write_private_file(&ledger.path(), ".legacy-fixture-", raw.as_bytes()).unwrap();
    assert_eq!(ledger.read().unwrap(), Selection::default());
    assert_eq!(
        fs::read_to_string(ledger.path()).unwrap(),
        format!("{raw}\n")
    );
    let command = Command {
        target: Target::Sqlite,
        action: Action::Disable,
        request_id: "old-id",
        expected_revision: 0,
    };
    let saved = ledger.confirm_at(command, &proof, &token, 101).unwrap();
    let bytes = fs::read(ledger.path()).unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(wire["payload"]["version"], 1);
    assert!(
        wire["payload"]["entries"][0]["commitment"]
            .get("target")
            .is_none()
    );
    assert_eq!(ledger.replay(command, &token).unwrap(), Some(saved));
}

#[test]
fn first_non_sqlite_confirmation_upgrades_atomically_and_preserves_old_receipts() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().canonicalize().unwrap();
    let ledger = Ledger::new(&root);
    let proof = proof(2, 'a');
    confirm_cycle(&ledger, &proof, 0, "legacy-disable", "legacy-reattach");
    ledger.complete_reattach(Target::Sqlite, 2, &proof).unwrap();
    let witness_path = root.join("builtin-persistence-reattached.sha256");
    let old_witness = fs::read(&witness_path).unwrap();
    let old = ledger.load().unwrap().0;
    let old_entries = serde_json::to_value(&old.entries).unwrap();
    let legacy = ledger
        .confirmed_receipt(Target::Sqlite, Action::Reattach, "legacy-reattach")
        .unwrap();

    let policy = Command {
        target: Target::Policy,
        action: Action::Disable,
        request_id: "policy-off",
        expected_revision: 3,
    };
    let preview = ledger.preview_at(policy, &proof, 102).unwrap();
    let (v1, current) = ledger.load().unwrap();
    assert_eq!(v1.version, 1);
    assert_eq!(current.state, State::Enabled);
    assert_eq!(serde_json::to_value(&v1.entries).unwrap(), old_entries);
    let pending = v1.pending.unwrap();
    assert_ne!(
        pending.commitment.token_digest,
        digest(preview.token.as_bytes())
    );
    assert!(
        serde_json::to_value(&pending.commitment)
            .unwrap()
            .get("target")
            .is_none()
    );
    for target in [Target::Sqlite, Target::Kernel] {
        let wrong = Command { target, ..policy };
        assert!(
            ledger
                .confirm_at(wrong, &proof, &preview.token, 103)
                .is_err()
        );
    }
    assert_eq!(ledger.load().unwrap().0.version, 1);

    let disabled = ledger
        .confirm_at(policy, &proof, &preview.token, 103)
        .unwrap();
    assert_eq!(disabled.target, Target::Policy);
    assert_eq!(disabled.revision, 4);
    let (v2, received) = ledger.load().unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(received, disabled);
    assert_eq!(fs::read(&witness_path).unwrap(), old_witness);
    assert_eq!(serde_json::to_value(&v2.entries[..3]).unwrap(), old_entries);
    assert_eq!(
        ledger
            .confirmed_receipt(Target::Sqlite, Action::Reattach, "legacy-reattach")
            .unwrap(),
        legacy
    );
    assert_eq!(
        ledger
            .confirmed_receipt(Target::Policy, Action::Disable, policy.request_id)
            .unwrap(),
        Some(disabled.clone())
    );
    assert!(
        ledger
            .confirmed_receipt(Target::Kernel, Action::Disable, policy.request_id)
            .is_err()
    );
    assert!(
        ledger
            .confirmed_receipt(Target::Policy, Action::Reattach, policy.request_id)
            .is_err()
    );

    let restore = Command {
        action: Action::Reattach,
        request_id: "policy-on",
        expected_revision: 4,
        ..policy
    };
    assert!(
        ledger
            .preview_at(
                Command {
                    target: Target::Kernel,
                    ..restore
                },
                &proof,
                104
            )
            .is_err()
    );
    let token = ledger.preview_at(restore, &proof, 104).unwrap();
    let pending = ledger
        .confirm_at(restore, &proof, &token.token, 105)
        .unwrap();
    assert_eq!(pending.target, Target::Policy);
    assert!(
        ledger
            .complete_reattach(Target::Kernel, pending.revision, &proof)
            .is_err()
    );
    let done = ledger
        .complete_reattach(Target::Policy, pending.revision, &proof)
        .unwrap();
    assert_eq!(done.target, Target::Sqlite);
    assert_eq!(done.revision, 6);
    assert_eq!(ledger.load().unwrap().0.version, 2);
    let kernel = Command {
        target: Target::Kernel,
        expected_revision: done.revision,
        ..policy
    };
    assert!(
        ledger.preview_at(kernel, &proof, 106).is_err(),
        "已提交标识必须保持全局唯一"
    );
    let kernel = Command {
        request_id: "kernel-off",
        ..kernel
    };
    let token = ledger.preview_at(kernel, &proof, 106).unwrap();
    let current = ledger
        .confirm_at(kernel, &proof, &token.token, 107)
        .unwrap();
    assert_eq!(current.target, Target::Kernel);
}

#[test]
fn versions_disagreeing_with_the_committed_targets_fail_closed() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = Ledger::new(&directory.path().canonicalize().unwrap());
    let proof = proof(2, 'a');
    let command = Command {
        target: Target::Kernel,
        action: Action::Disable,
        request_id: "kernel-off",
        expected_revision: 0,
    };
    let preview = ledger.preview_at(command, &proof, 100).unwrap();
    ledger
        .confirm_at(command, &proof, &preview.token, 101)
        .unwrap();
    let (mut payload, _) = ledger.load().unwrap();
    payload.version = 1;
    assert!(payload.validate().is_err(), "旧格式不能接受新增目标");
    let mut empty = Payload::empty();
    empty.version = 2;
    assert!(empty.validate().is_err(), "v2 必须包含首次非 SQLite 确认");
}

#[test]
fn transitions_and_original_receipts_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let maintenance = proof(8, 'a');
    let original = Ledger::new(&root);
    assert_eq!(original.read().unwrap(), Selection::default());
    let disable = Command {
        target: Target::Sqlite,
        action: Action::Disable,
        request_id: "disable-8",
        expected_revision: 0,
    };
    let token = original.preview_at(disable, &maintenance, 100).unwrap();
    assert_eq!(token.expires_at_unix_seconds, 160);
    assert!(
        !fs::read_to_string(original.path())
            .unwrap()
            .contains(&token.token)
    );

    let ledger = Ledger::new(&root);
    let disabled = ledger
        .confirm_at(disable, &maintenance, &token.token, 159)
        .unwrap();
    assert_eq!(
        disabled,
        Selection {
            target: Target::Sqlite,
            revision: 1,
            state: State::Disabled {
                proof: maintenance.clone()
            },
        }
    );
    let reattach = Command {
        target: Target::Sqlite,
        action: Action::Reattach,
        request_id: "reattach-8",
        expected_revision: 1,
    };
    assert!(ledger.preview_at(reattach, &proof(9, 'b'), 200).is_err());
    let resume = ledger.preview_at(reattach, &maintenance, 200).unwrap();
    let pending = ledger
        .confirm_at(reattach, &maintenance, &resume.token, 200)
        .unwrap();
    assert_eq!(
        pending,
        Selection {
            target: Target::Sqlite,
            revision: 2,
            state: State::ReattachPending {
                proof: maintenance.clone()
            },
        }
    );
    let restart = Ledger::new(&root);
    assert_eq!(restart.read().unwrap(), pending);
    assert!(
        restart
            .complete_reattach(Target::Sqlite, 1, &maintenance)
            .is_err()
    );
    assert!(
        restart
            .complete_reattach(Target::Sqlite, 2, &proof(8, 'b'))
            .is_err()
    );
    let restored = restart
        .complete_reattach(Target::Sqlite, 2, &maintenance)
        .unwrap();
    assert_eq!(
        restored,
        Selection {
            target: Target::Sqlite,
            revision: 3,
            state: State::Enabled
        }
    );
    let restarted = Ledger::new(&root);
    assert_eq!(
        restarted
            .complete_reattach(Target::Sqlite, 2, &maintenance)
            .unwrap(),
        restored
    );
    assert_eq!(
        restarted.replay(disable, &token.token).unwrap(),
        Some(disabled)
    );
    assert_eq!(
        restarted.replay(reattach, &resume.token).unwrap(),
        Some(pending)
    );
    assert!(restarted.replay(disable, &resume.token).is_err());
    assert_eq!(restarted.read().unwrap(), restored);
}

#[test]
fn visible_reattachment_without_its_exact_witness_stays_pending() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let ledger = Ledger::new(&root);
    let maintenance = proof(8, 'a');
    confirm_cycle(&ledger, &maintenance, 0, "disable-first", "reattach-first");
    ledger
        .complete_reattach(Target::Sqlite, 2, &maintenance)
        .unwrap();
    confirm_cycle(&ledger, &maintenance, 3, "disable-next", "reattach-next");

    // 模拟新账本已原子替换，但尚未确认同步并发布本次完成见证。
    let (mut payload, pending) = ledger.load().unwrap();
    payload.entries.push(Entry::ReattachedVerified {
        target: None,
        expected_revision: pending.revision,
        proof: maintenance.clone(),
    });
    ledger.save(payload).unwrap();

    let restarted = Ledger::new(&root);
    assert_eq!(restarted.read().unwrap(), pending);
    assert!(
        restarted
            .complete_reattach(Target::Sqlite, 5, &proof(8, 'b'))
            .is_err()
    );
    assert_eq!(restarted.read().unwrap(), pending);
    assert_eq!(
        restarted
            .complete_reattach(Target::Sqlite, 5, &maintenance)
            .unwrap(),
        Selection {
            target: Target::Sqlite,
            revision: 6,
            state: State::Enabled
        }
    );
    assert_eq!(Ledger::new(&root).read().unwrap().state, State::Enabled);
}

#[test]
fn legacy_completed_reattachment_remains_enabled_without_witness() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let ledger = Ledger::new(&root);
    let maintenance = proof(8, 'a');
    confirm_cycle(
        &ledger,
        &maintenance,
        0,
        "legacy-disable",
        "legacy-reattach",
    );
    let (mut payload, pending) = ledger.load().unwrap();
    payload.entries.push(Entry::Reattached {
        expected_revision: pending.revision,
        proof: maintenance,
    });
    ledger.save(payload).unwrap();
    assert_eq!(Ledger::new(&root).read().unwrap().state, State::Enabled);
}

#[test]
fn surviving_completion_witness_cannot_be_treated_as_a_fresh_installation() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let ledger = Ledger::new(&root);
    let maintenance = proof(8, 'a');
    let command = Command {
        target: Target::Sqlite,
        action: Action::Disable,
        request_id: "first-disable",
        expected_revision: 0,
    };
    ledger.preview_at(command, &maintenance, 100).unwrap();
    let first_preview = fs::read(ledger.path()).unwrap();
    confirm_cycle(
        &ledger,
        &maintenance,
        0,
        command.request_id,
        "first-reattach",
    );
    ledger
        .complete_reattach(Target::Sqlite, 2, &maintenance)
        .unwrap();

    fs::remove_file(root.join(WITNESS_NAME)).unwrap();
    fs::remove_file(ledger.path()).unwrap();
    let restarted = Ledger::new(&root);
    assert!(matches!(restarted.read(), Err(error) if error.kind() == io::ErrorKind::InvalidData));
    assert!(restarted.preview_at(command, &maintenance, 102).is_err());
    assert!(!restarted.path().exists());

    // 首次预览是合法的未初始化账本，但与已存在的完成见证冲突。
    write_private_file(
        &restarted.path(),
        ".fixture-",
        first_preview.strip_suffix(b"\n").unwrap(),
    )
    .unwrap();
    assert!(matches!(restarted.read(), Err(error) if error.kind() == io::ErrorKind::InvalidData));
    assert_eq!(fs::read(restarted.path()).unwrap(), first_preview);
}

#[test]
fn completion_witness_rejects_a_ledger_replaced_by_an_older_valid_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let ledger = Ledger::new(&root);
    let maintenance = proof(8, 'a');
    confirm_cycle(&ledger, &maintenance, 0, "disable", "reattach");
    let (older, _) = ledger.load().unwrap();
    ledger
        .complete_reattach(Target::Sqlite, 2, &maintenance)
        .unwrap();

    ledger.save(older).unwrap();
    let restarted = Ledger::new(&root);
    assert!(matches!(restarted.read(), Err(error) if error.kind() == io::ErrorKind::InvalidData));
    assert!(
        restarted
            .complete_reattach(Target::Sqlite, 2, &maintenance)
            .is_err()
    );
}

#[test]
fn completion_witness_cannot_authorize_a_different_confirmation_at_the_same_revision() {
    let completed_dir = tempfile::tempdir().unwrap();
    let completed_root = completed_dir.path().canonicalize().unwrap();
    let completed = Ledger::new(&completed_root);
    let maintenance = proof(8, 'a');
    confirm_cycle(&completed, &maintenance, 0, "disable", "reattach");
    completed
        .complete_reattach(Target::Sqlite, 2, &maintenance)
        .unwrap();

    for request in ["another-reattach", "reattach"] {
        let branched_dir = tempfile::tempdir().unwrap();
        let branched_root = branched_dir.path().canonicalize().unwrap();
        let branched = Ledger::new(&branched_root);
        // 两条链共享维护证明和修订号，但各自签发独立确认令牌。
        confirm_cycle(&branched, &maintenance, 0, "disable", request);
        let (mut payload, pending) = branched.load().unwrap();
        payload.entries.push(Entry::ReattachedVerified {
            target: None,
            expected_revision: pending.revision,
            proof: maintenance.clone(),
        });
        branched.save(payload).unwrap();
        let witness_name = "builtin-persistence-reattached.sha256";
        fs::copy(
            completed_root.join(witness_name),
            branched_root.join(witness_name),
        )
        .unwrap();
        assert!(
            matches!(branched.read(), Err(error) if error.kind() == io::ErrorKind::InvalidData),
            "不同确认请求的完成见证不能授权启用"
        );
    }
}

fn confirm_cycle(
    ledger: &Ledger,
    proof: &MaintenanceProof,
    previous: u64,
    disable: &str,
    reattach: &str,
) {
    for (action, request_id, expected_revision) in [
        (Action::Disable, disable, previous),
        (Action::Reattach, reattach, previous + 1),
    ] {
        let command = Command {
            target: Target::Sqlite,
            action,
            request_id,
            expected_revision,
        };
        let preview = ledger.preview_at(command, proof, 100).unwrap();
        ledger
            .confirm_at(command, proof, &preview.token, 101)
            .unwrap();
    }
}

#[test]
fn confirmation_binds_command_proof_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::new(&dir.path().canonicalize().unwrap());
    let maintenance = proof(5, 'd');
    let command = Command {
        target: Target::Sqlite,
        action: Action::Disable,
        request_id: "disable",
        expected_revision: 0,
    };
    let stale = ledger.preview_at(command, &maintenance, 100).unwrap();
    let preview = ledger.preview_at(command, &maintenance, 101).unwrap();
    assert_ne!(preview.token, stale.token);
    let wrong_proof = proof(6, 'd');
    for (different, evidence, token, now) in [
        (command, &maintenance, stale.token.as_str(), 102),
        (command, &maintenance, preview.token.as_str(), 100),
        (command, &maintenance, preview.token.as_str(), 161),
        (
            Command {
                target: Target::Sqlite,
                action: Action::Reattach,
                ..command
            },
            &maintenance,
            preview.token.as_str(),
            102,
        ),
        (
            Command {
                request_id: "other",
                ..command
            },
            &maintenance,
            preview.token.as_str(),
            102,
        ),
        (
            Command {
                expected_revision: 1,
                ..command
            },
            &maintenance,
            preview.token.as_str(),
            102,
        ),
        (command, &wrong_proof, preview.token.as_str(), 102),
    ] {
        assert!(ledger.confirm_at(different, evidence, token, now).is_err());
    }
    assert_eq!(ledger.read().unwrap(), Selection::default());
    assert!(ledger.replay(command, &preview.token).unwrap().is_none());
    assert!(
        ledger
            .confirm_at(command, &maintenance, &preview.token, 160)
            .is_ok()
    );
}

#[test]
fn corrupted_entries_and_unexpected_fields_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::new(&dir.path().canonicalize().unwrap());
    let command = Command {
        target: Target::Sqlite,
        action: Action::Disable,
        request_id: "disable",
        expected_revision: 0,
    };
    let maintenance = proof(3, 'b');
    let preview = ledger.preview_at(command, &maintenance, 100).unwrap();
    ledger
        .confirm_at(command, &maintenance, &preview.token, 101)
        .unwrap();
    let raw = fs::read(ledger.path()).unwrap();
    let intact: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    for (key, corrupted) in [
        ("expected_revision", serde_json::json!(9)),
        ("token_digest", serde_json::json!("not-a-digest")),
        ("target", serde_json::Value::Null),
        ("unexpected", serde_json::json!("unrecognized")),
    ] {
        let mut changed = intact.clone();
        changed["payload"]["entries"][0]["commitment"][key] = corrupted;
        let bytes = serde_json::to_vec(&changed).unwrap();
        write_private_file(&ledger.path(), ".fixture-", &bytes).unwrap();
        assert_eq!(
            ledger.read().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            ledger.replay(command, &preview.token).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(ledger.preview_at(command, &maintenance, 102).is_err());
        assert_eq!(
            fs::read(ledger.path()).unwrap(),
            [&bytes[..], b"\n"].concat()
        );
    }
    let mut record: FileRecord = serde_json::from_slice(&raw).unwrap();
    let Entry::Confirmed { commitment } = &mut record.payload.entries[0] else {
        panic!("夹具缺少确认回执");
    };
    commitment.expected_revision = 9;
    record.sha256 = digest(&serde_json::to_vec(&record.payload).unwrap());
    write_private_file(
        &ledger.path(),
        ".fixture-",
        &serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    assert_eq!(
        ledger.read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn ledger_rejects_directories_and_hard_links() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let ledger = Ledger::new(&root);
    fs::create_dir(ledger.path()).unwrap();
    assert_eq!(
        ledger.read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::remove_dir(ledger.path()).unwrap();
    let other = root.join("ordinary.json");
    ledger.save(Payload::empty()).unwrap();
    fs::rename(ledger.path(), &other).unwrap();
    fs::hard_link(other, ledger.path()).unwrap();
    assert_eq!(
        ledger.read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn losing_the_ledger_after_first_confirm_fails_closed_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let ledger = Ledger::new(&root);
    let command = Command {
        target: Target::Sqlite,
        action: Action::Disable,
        request_id: "disable",
        expected_revision: 0,
    };
    let maintenance = proof(3, 'b');
    let preview = ledger.preview_at(command, &maintenance, 100).unwrap();
    assert!(!root.join(WITNESS_NAME).exists());
    // 模拟在见证落盘和选版事务之间崩溃，原维护证明仍可继续同一次确认。
    ledger.files.ensure_witness().unwrap();
    let restarted = Ledger::new(&root);
    assert_eq!(restarted.read().unwrap(), Selection::default());
    restarted
        .confirm_at(command, &maintenance, &preview.token, 101)
        .unwrap();
    assert!(root.join(WITNESS_NAME).is_file());

    fs::remove_file(ledger.path()).unwrap();
    let restarted = Ledger::new(&root);
    assert!(matches!(restarted.read(), Err(error) if error.kind() == io::ErrorKind::InvalidData));
    assert!(restarted.preview_at(command, &maintenance, 102).is_err());
    assert!(!restarted.path().exists(), "不能静默重建失踪的选版账本");
}

#[cfg(unix)]
#[test]
fn ledger_rejects_symlink_files_and_directory_aliases() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let alias = root.join("alias");
    symlink(&root, &alias).unwrap();
    assert_eq!(
        Ledger::new(&alias).read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let ledger = Ledger::new(&root);
    symlink(root.join("missing"), ledger.path()).unwrap();
    assert_eq!(
        ledger.read().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}
