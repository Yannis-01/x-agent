//! Compatibility catalog selection regression tests.

use super::*;

/// UT for OpenCode bundle selection after modification-time sorting.
///
/// # Brief
/// - Supply two case variants of `SKILL.md` in one directory.
/// - Keep the first variant and suppress both the later variant and ordinary siblings.
#[test]
fn ut_open_code_directory_keeps_only_the_first_skill_bundle() {
    let mut files = vec![
        PathBuf::from("root/review/skill.md"),
        PathBuf::from("root/review/notes.md"),
        PathBuf::from("root/review/SKILL.md"),
        PathBuf::from("root/other/plain.md"),
    ];

    retain_first_skill_bundle_per_directory(&mut files);

    assert_eq!(
        files,
        [
            PathBuf::from("root/review/skill.md"),
            PathBuf::from("root/other/plain.md")
        ]
    );
}

/// UT for case-insensitive OpenCode Markdown discovery.
#[test]
fn ut_open_code_discovers_uppercase_markdown_extensions() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("review");
    std::fs::create_dir_all(&directory).unwrap();
    let bundle = directory.join("SKILL.MD");
    std::fs::write(&bundle, "---\nname: review\n---\nReview.\n").unwrap();

    assert_eq!(
        compat_skill_files(root.path(), CompatKind::OpenCode),
        [bundle]
    );
}

/// UT for case-insensitive Claude and agents bundle filenames.
///
/// # Brief
/// - Create mixed-case `SKILL.md` variants in both compatibility families.
/// - Verify both are retained while unrelated Markdown files are excluded.
#[test]
fn ut_claude_and_agents_discover_mixed_case_skill_bundles() {
    let root = tempfile::tempdir().unwrap();
    for (directory, filename, kind) in [
        ("claude", "skill.MD", CompatKind::Claude),
        ("agents", "SKILL.MD", CompatKind::Agents),
    ] {
        let skill = root.path().join(directory).join("review");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join(filename), "---\nname: review\n---\nReview.\n").unwrap();
        fs::write(skill.join("notes.md"), "not a bundle").unwrap();

        let files = compat_skill_files(&root.path().join(directory), kind);
        assert_eq!(files.len(), 1, "{directory}");
        assert_eq!(
            files[0].file_name().and_then(|name| name.to_str()),
            Some(filename)
        );
    }
}
