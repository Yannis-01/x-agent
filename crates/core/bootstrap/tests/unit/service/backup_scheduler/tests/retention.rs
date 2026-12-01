//! 验证会话删除与过期 WAL 清理并发时仍有独立历史恢复点。

use super::*;
use crate::service::backup_catalog::continuous::{
    candidates, create_generation, remove_generation,
};
use codeagent_plugin_session_management::storage::{SessionDeletion, SessionDeletionFence};
use std::time::Instant;

#[test]
fn cancellation_after_retirement_intent_preserves_the_published_generation() {
    let (_temp, scheduler) = fixture();
    let archive = historical_generation(&scheduler, Some(1));
    let root = archive.parent().unwrap();
    let error = remove_generation(&archive, || {
        // 只有实际写出清理意图才触发取消，覆盖准备完成到改名之间的边界。
        fs::read_dir(root).unwrap().any(|entry| {
            fs::read(entry.unwrap().path().join("retention-intent"))
                .is_ok_and(|bytes| bytes == b"retired-by-retention-v1\n")
        })
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(archive.join(MANIFEST_FILE).is_file());
    assert!(archive.join(DATABASE_FILE).is_file());
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn a_busy_retired_generation_does_not_delay_independent_cleanup() {
    use crate::service::backup_catalog::continuous::pending_removals;
    use std::os::windows::fs::OpenOptionsExt;

    let (_temp, scheduler) = fixture();
    let expired = historical_generation(&scheduler, Some(1));
    let root = expired.parent().unwrap();
    for name in ["retired-Drill1", "retired-Drill2"] {
        let retired = root.join(name);
        fs::create_dir_all(retired.join("generation")).unwrap();
        fs::write(
            retired.join("retention-intent"),
            b"retired-by-retention-v1\n",
        )
        .unwrap();
        fs::write(retired.join("generation").join(DATABASE_FILE), b"pending").unwrap();
    }
    let pending = pending_removals(&scheduler.directory, || false).unwrap();
    let [busy, independent] = pending.as_slice() else {
        panic!("预期两个退役归档");
    };
    // 允许读写句柄共享，但阻止 Windows 删除。按目录的实际枚举顺序锁住第一项。
    let blocked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x3)
        .open(busy.join("generation").join(DATABASE_FILE))
        .unwrap();

    let error = scheduler.capture_wal(None, true).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(32));
    assert!(busy.is_dir());
    assert!(!independent.exists(), "失败项目不能阻止后续已退役项清理");
    assert!(!expired.exists(), "失败项目不能阻止新到期项清理");

    drop(blocked);
    scheduler.capture_wal(None, true).unwrap();
    assert!(busy.is_dir(), "返回首个错误使同一归档代先短暂退避");
    scheduler.wal.lock().unwrap().next_history_check = Some(Instant::now());
    scheduler.capture_wal(None, true).unwrap();
    assert!(!busy.exists());
}

fn historical_generation(scheduler: &BackupScheduler, completed_at: Option<u64>) -> PathBuf {
    let directory = create_generation(&scheduler.directory).unwrap();
    let mut manifest = scheduler
        .store
        .create_backup(directory.path().join(DATABASE_FILE))
        .unwrap();
    if let Some(completed_at) = completed_at {
        manifest.completed_at_unix_seconds = completed_at;
    }
    manifest
        .write_json(directory.path().join(MANIFEST_FILE))
        .unwrap();
    directory.keep()
}

#[test]
fn periodic_capture_prunes_expired_history_without_rotating_the_active_generation() {
    let (temp, mut scheduler) = fixture();
    let fence = SessionDeletionFence::open(&temp.path().join("fences.sqlite")).unwrap();
    scheduler.status = BackupStatus::default().with_deletion_fence(fence);
    let independent = historical_generation(&scheduler, Some(1));
    scheduler
        .store
        .create_session("introduced", "w", "c", UTC_NOW, UTC_NOW)
        .unwrap();
    let recent = historical_generation(&scheduler, None);
    scheduler.capture_wal(None, true).unwrap();
    // 在下一轮定期清理前准备届时已过期的备份，保持活动代空闲。
    let expired = historical_generation(&scheduler, Some(2));
    let active = candidates(&scheduler.directory)
        .unwrap()
        .into_iter()
        .map(|candidate| candidate.path)
        .find(|path| path != &independent && path != &expired && path != &recent)
        .unwrap();

    scheduler.capture_wal(None, true).unwrap();
    assert!(expired.exists(), "保留检查尚未到期");
    scheduler.wal.lock().unwrap().next_history_check = Some(Instant::now());
    scheduler.capture_wal(None, true).unwrap();

    assert!(!expired.exists(), "没有轮换也应清理已过期的冗余代");
    assert!(active.is_dir());
    assert!(recent.is_dir());
    assert!(independent.is_dir());
    assert_eq!(fs::read_dir(active.parent().unwrap()).unwrap().count(), 3);
}

#[test]
fn expired_history_survives_a_damaged_active_base_and_cleanup_can_retry() {
    let (_temp, scheduler) = fixture();
    let expired = historical_generation(&scheduler, Some(1));
    scheduler.finish_wal_capture().unwrap();
    let base = scheduler
        .wal
        .lock()
        .unwrap()
        .generation
        .as_ref()
        .unwrap()
        .archive_directory()
        .join(DATABASE_FILE);
    let verified = fs::read(&base).unwrap();
    // 保持文件长度，仅改变内容，强制重新检验基线摘要才能发现损坏。
    let mut damaged = verified.clone();
    damaged[0] ^= 1;
    fs::write(&base, damaged).unwrap();
    assert!(scheduler.capture_wal(None, true).is_err());
    assert!(expired.is_dir());

    fs::write(&base, verified).unwrap();
    scheduler.capture_wal(None, true).unwrap();
    assert!(expired.is_dir(), "清理失败后先退避");
    scheduler.wal.lock().unwrap().next_history_check = Some(Instant::now());
    scheduler.capture_wal(None, true).unwrap();
    assert!(!expired.exists());
}

#[test]
fn next_retention_check_retries_interrupted_generation_removal() {
    let (_temp, scheduler) = fixture();
    let expired = historical_generation(&scheduler, Some(1));
    let root = expired.parent().unwrap();
    let retired = root.join("retired-Drill1");
    let payload = retired.join("generation");
    fs::create_dir(&retired).unwrap();
    fs::write(
        retired.join("retention-intent"),
        b"retired-by-retention-v1\n",
    )
    .unwrap();
    fs::rename(&expired, &payload).unwrap();
    // 模拟已有保留许可、移出恢复目录后，清理进程只删掉清单便退出。
    fs::remove_file(payload.join(MANIFEST_FILE)).unwrap();
    assert!(payload.join(DATABASE_FILE).is_file());

    let foreign = root.join("retired-Drill2/generation");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(
        foreign.parent().unwrap().join("retention-intent"),
        b"retired-by-retention-v1\n",
    )
    .unwrap();
    fs::write(foreign.join("operator-note.txt"), b"keep").unwrap();
    let unmarked = root.join("retired-Drill3/generation");
    fs::create_dir_all(&unmarked).unwrap();
    fs::write(unmarked.join(DATABASE_FILE), b"keep").unwrap();
    scheduler.capture_wal(None, true).unwrap();

    assert!(!retired.exists(), "后续检查必须清理暂存的部分归档");
    assert_eq!(
        fs::read(foreign.join("operator-note.txt")).unwrap(),
        b"keep"
    );
    assert_eq!(fs::read(unmarked.join(DATABASE_FILE)).unwrap(), b"keep");
    let recovery_points = candidates(&scheduler.directory).unwrap();
    assert_eq!(recovery_points.len(), 1);
    assert!(!recovery_points[0].path.starts_with(&retired));
}

#[test]
fn wal_retention_keeps_a_verified_generation_independent_of_the_active_session_set() {
    let (temp, mut scheduler) = fixture();
    let fence = SessionDeletionFence::open(&temp.path().join("fences.sqlite")).unwrap();
    scheduler.status = BackupStatus::default().with_deletion_fence(fence.clone());
    let image = || {
        let directory = create_generation(&scheduler.directory).unwrap();
        let manifest = scheduler
            .store
            .create_backup(directory.path().join(DATABASE_FILE))
            .unwrap();
        manifest
            .write_json(directory.path().join(MANIFEST_FILE))
            .unwrap();
        (directory.keep(), manifest)
    };
    let (safe, _) = image();
    scheduler
        .store
        .create_session("deleted", "w", "c", UTC_NOW, UTC_NOW)
        .unwrap();
    let (redundant, _) = image();
    let (active, manifest) = image();

    scheduler
        .prune_generations_before(&active, &manifest, u64::MAX, || false)
        .unwrap();
    assert!(safe.is_dir());
    assert!(!redundant.exists());

    let command = SessionDeletion {
        session_id: "deleted",
        owner_id: "u",
        expected_version: 0,
        request_id: "delete",
        idempotency_key: "delete",
    };
    scheduler
        .store
        .prepare_session_deletion(command, &[1; 32])
        .unwrap();
    scheduler
        .store
        .confirm_session_deletion_with_fence(command, &[1; 32], UTC_NOW, &[], &fence)
        .unwrap();
    scheduler
        .prune_generations_before(&active, &manifest, u64::MAX, || false)
        .unwrap();
    assert!(safe.is_dir());
}
