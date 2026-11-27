//! 以 SQLite 自身生成的 WAL 验证独立副本中的回放。

use super::*;
use crate::storage::{WalArchive, WalSegment};

struct Fixture {
    work: tempfile::TempDir,
    base: BackupManifest,
    archive: WalArchive,
    segments: Vec<PathBuf>,
}

fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn fixture() -> Fixture {
    let work = tempfile::tempdir().unwrap();
    let db = SqliteStore::open_in_memory().unwrap();
    let base_path = work.path().join("base.sqlite");
    let base = db.create_backup(&base_path).unwrap();
    let source = work.path().join("isolated.sqlite");
    fs::copy(base_path, &source).unwrap();
    let sqlite = Connection::open(&source).unwrap();
    let mode: String = sqlite
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    sqlite.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    let wal_mode_base_sha256 = hex(&fs::read(&source).unwrap());
    sqlite
        .execute(
            "INSERT INTO workspaces(workspace_id, owner_id, root_path, policy_snapshot_id, created_at, updated_at)
             VALUES ('first', 'local-user', '/first', 'policy', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            [],
        )
        .unwrap();
    let wal_path = sidecars(&source).next().unwrap();
    let split = fs::metadata(&wal_path).unwrap().len() as usize;
    sqlite
        .execute(
            "INSERT INTO workspaces(workspace_id, owner_id, root_path, policy_snapshot_id, created_at, updated_at)
             VALUES ('second', 'local-user', '/second', 'policy', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            [],
        )
        .unwrap();
    let wal = fs::read(&wal_path).unwrap();
    let page_size = u32::from_be_bytes(wal[8..12].try_into().unwrap()) as usize;
    let frame_size = page_size + 24;
    let expected = SqliteStore::create_recoverable_file_backup(
        &source,
        work.path().join("expected.sqlite"),
        "v1",
        || false,
    )
    .unwrap();
    let segments = [
        (
            work.path().join("segment-1"),
            &wal[..split],
            1,
            (split - 32) / frame_size,
        ),
        (
            work.path().join("segment-2"),
            &wal[split..],
            (split - 32) / frame_size + 1,
            (wal.len() - 32) / frame_size,
        ),
    ];
    let archive = WalArchive {
        format_version: 1,
        base_sha256: base.sha256.clone(),
        wal_mode_base_sha256,
        final_image_sha256: expected.sha256,
        segments: segments
            .iter()
            .map(|(path, bytes, first, last)| {
                fs::write(path, bytes).unwrap();
                WalSegment {
                    first_frame: *first as u64,
                    last_frame: *last as u64,
                    sha256: hex(bytes),
                }
            })
            .collect(),
    };
    let segments = segments.map(|(path, _, _, _)| path).to_vec();
    Fixture {
        work,
        base,
        archive,
        segments,
    }
}

impl Fixture {
    fn replay(&self, destination: &Path) -> Result<BackupManifest, BackupError> {
        SqliteStore::replay_wal_archive(
            self.work.path().join("base.sqlite"),
            &self.base,
            &self.archive,
            &self.segments,
            destination,
            "v1",
            || false,
        )
    }
}

#[test]
fn replays_contiguous_committed_segments_to_a_verified_standalone_image() {
    let fixture = fixture();
    let restored = fixture.work.path().join("restored.sqlite");
    let manifest = fixture.replay(&restored).unwrap();
    assert_eq!(manifest.sha256, fixture.archive.final_image_sha256);
    assert!(sidecars(&restored).all(|path| !path.exists()));
    let sqlite = Connection::open_with_flags(&restored, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let count: i64 = sqlite
        .query_row("SELECT COUNT(*) FROM workspaces", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 2);
    let baseline = fs::read(fixture.work.path().join("base.sqlite")).unwrap();
    assert_eq!(hex(&baseline), fixture.archive.base_sha256);
}

#[test]
fn rejects_a_wrong_base_gap_and_wrong_result_without_publishing_a_file() {
    let mut fixture = fixture();
    let restored = fixture.work.path().join("restored.sqlite");
    let correct = std::mem::replace(&mut fixture.archive.wal_mode_base_sha256, "0".repeat(64));
    assert!(fixture.replay(&restored).is_err());
    fixture.archive.wal_mode_base_sha256 = correct;
    fixture.archive.segments[1].first_frame += 1;
    assert!(fixture.replay(&restored).is_err());
    fixture.archive.segments[1].first_frame -= 1;
    fixture.archive.final_image_sha256 = "0".repeat(64);
    assert!(fixture.replay(&restored).is_err());
    assert!(!restored.exists());
}

#[test]
fn rejects_wal_frames_with_a_valid_segment_digest_but_invalid_sqlite_checksum() {
    let mut fixture = fixture();
    let restored = fixture.work.path().join("restored.sqlite");
    let mut bytes = fs::read(&fixture.segments[1]).unwrap();
    let last = bytes.last_mut().unwrap();
    *last ^= 1;
    fixture.archive.segments[1].sha256 = hex(&bytes);
    fs::write(&fixture.segments[1], bytes).unwrap();
    assert!(fixture.replay(&restored).is_err());
    assert!(!restored.exists());
}

#[test]
fn rejects_a_checksum_valid_segment_with_no_commit_at_its_boundary() {
    let mut fixture = fixture();
    let restored = fixture.work.path().join("restored.sqlite");
    let mut first = fs::read(&fixture.segments[0]).unwrap();
    let page_size = u32::from_be_bytes(first[8..12].try_into().unwrap()) as usize;
    let frame_size = page_size + 24;
    assert!(fixture.archive.segments[0].last_frame > 1);
    first.truncate(first.len() - frame_size);
    let last_header = first.len() - frame_size;
    assert_eq!(&first[last_header + 4..last_header + 8], &[0; 4]);
    fs::write(&fixture.segments[0], &first).unwrap();
    fixture.segments.truncate(1);
    fixture.archive.segments.truncate(1);
    fixture.archive.segments[0].last_frame -= 1;
    fixture.archive.segments[0].sha256 = hex(&first);
    assert!(
        matches!(fixture.replay(&restored), Err(BackupError::Invalid(detail))
        if detail.contains("without a commit frame"))
    );
    assert!(!restored.exists());
}

#[test]
fn rejects_declared_wal_size_before_reading_that_segment() {
    let mut fixture = fixture();
    let restored = fixture.work.path().join("restored.sqlite");
    fixture.segments.truncate(1);
    fixture.archive.segments.truncate(1);
    fixture.archive.segments[0].last_frame = 1_000_000;
    fs::remove_file(&fixture.segments[0]).unwrap();
    assert!(
        matches!(fixture.replay(&restored), Err(BackupError::Invalid(detail))
        if detail.contains("archive exceeds the recovery byte limit"))
    );
    assert!(!restored.exists());
}
