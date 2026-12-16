use super::*;
use std::fs;

#[test]
fn creates_generation_directories_and_coverage_gap_markers() {
    let root = tempfile::tempdir().unwrap();
    let generation = create_generation(root.path()).unwrap();
    let path = generation.path();
    assert!(path.parent().unwrap().ends_with(ROOT));
    assert!(is_generation_name(
        path.file_name().and_then(|name| name.to_str()).unwrap()
    ));
    assert!(!is_generation_name("generation-short"));
    assert!(is_sha256_digest(&"a".repeat(64)));
    assert!(!is_sha256_digest(&"A".repeat(64)));

    mark_coverage_gap(path, CoverageGapReason::SourceGenerationChanged).unwrap();
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(path.join(COVERAGE_GAP)).unwrap()).unwrap();
    assert_eq!(
        marker,
        serde_json::json!({"reason": "wal_source_generation_changed"})
    );
}

#[test]
fn removal_keeps_unknown_objects_and_finishes_known_payloads() {
    let root = tempfile::tempdir().unwrap();
    let backups = root.path().join("backups");
    let generation = create_generation(&backups).unwrap();
    let path = generation.keep();
    fs::write(path.join(DATABASE_FILE), b"database").unwrap();
    fs::write(path.join(MANIFEST_FILE), b"{}").unwrap();
    fs::write(path.join(ARCHIVE), b"{}").unwrap();
    fs::write(path.join("notes.txt"), b"keep").unwrap();

    remove_generation(&path, || false).unwrap();
    assert!(path.join("notes.txt").is_file());

    fs::remove_file(path.join("notes.txt")).unwrap();
    remove_generation(&path, || false).unwrap();
    assert!(!path.exists());
    assert!(pending_removals(&backups, || false).unwrap().is_empty());
}

#[test]
fn resumes_cleanup_of_an_interrupted_retirement() {
    let root = tempfile::tempdir().unwrap();
    let backups = root.path().join("backups");
    let generation = create_generation(&backups).unwrap();
    let path = generation.keep();
    fs::write(path.join(DATABASE_FILE), b"database").unwrap();

    let retired = path.parent().unwrap().join("retired-AbC123");
    fs::create_dir(&retired).unwrap();
    fs::write(
        retired.join("retention-intent"),
        b"retired-by-retention-v1\n",
    )
    .unwrap();
    let payload = retired.join("generation");
    fs::rename(&path, &payload).unwrap();
    fs::write(payload.join("operator-note.txt"), b"keep").unwrap();
    assert!(
        pending_removals(&backups, || false)
            .unwrap()
            .contains(&retired)
    );

    finish_removal(&retired, &|| false).unwrap();
    assert!(payload.join("operator-note.txt").is_file());

    fs::remove_file(payload.join("operator-note.txt")).unwrap();
    finish_removal(&retired, &|| false).unwrap();
    assert!(!retired.exists());
}
