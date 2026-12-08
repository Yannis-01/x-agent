//! 团队档案层的契约级行为：不存在与损坏的分野、并发保存的合并、失败不破坏旧档案、
//! 目录按需创建与列表的降级。
//!
//! 用例走真实的档案层，只把上游 `FileSystemService` 换成直连临时目录的替身（见
//! `tests/support/team.rs` 的说明）：断言落在"磁盘上还有没有那个文件、字节变没变、返回的
//! revision 是几"，不依赖实现内部结构。

mod support;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::TeamManifest;
use fs_contracts::FsErrorCode;

use codeagent_plugin_agent_coordination::team::TeamArchive;
use support::team::TeamHarness;

/// 一份档案里的成员名，按原位顺序。
fn member_names(manifest: &TeamManifest) -> Vec<&str> {
    manifest
        .members
        .iter()
        .map(|member| member.name.as_str())
        .collect()
}

#[tokio::test]
async fn a_missing_team_is_distinct_from_a_corrupt_archive() {
    let harness = TeamHarness::new();
    let archive = harness.archive();

    let missing = archive.load("nope").await.unwrap_err();
    assert!(
        matches!(missing, AgentCoordinationError::TeamNotFound { ref team_name } if team_name == "nope"),
        "a missing archive is its own error: {missing:?}"
    );

    harness.write_manifest_raw("broken", "{not json");
    let before = harness.manifest_text("broken");
    let corrupt = archive.load("broken").await.unwrap_err();
    assert!(
        matches!(corrupt, AgentCoordinationError::ArchiveCorrupt { ref team_name } if team_name == "broken"),
        "a file that does not parse is corrupt, not missing: {corrupt:?}"
    );
    // 损坏的档案是运维唯一能拿到的证据：读取不得留下任何改动。
    assert_eq!(harness.manifest_text("broken"), before);
}

#[tokio::test]
async fn a_corrupt_archive_is_never_overwritten_by_a_save() {
    let harness = TeamHarness::new();
    harness.write_manifest_raw("broken", "{not json");
    let before = harness.manifest_text("broken");

    let error = harness
        .archive()
        .save(harness.manifest("broken", 0), 0)
        .await
        .unwrap_err();

    assert!(
        matches!(error, AgentCoordinationError::ArchiveCorrupt { .. }),
        "saving over a corrupt archive must fail instead of guessing: {error:?}"
    );
    assert_eq!(harness.manifest_text("broken"), before);
}

#[tokio::test]
async fn saving_with_a_stale_revision_keeps_the_other_writers_members() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let archive = harness.archive();

    // 起点：一支空团队，档案 revision 0。
    let seeded = archive
        .save(harness.manifest("alpha", 0), 0)
        .await
        .expect("the first save creates the archive");
    assert_eq!(seeded.revision, 0);

    // 写者 A：基于 revision 0 把自己的成员写进去。
    let first = archive
        .save(harness.manifest_with_member("alpha", 0, "alpha"), 0)
        .await
        .expect("a save on the current revision succeeds");
    assert_eq!(first.revision, 1);
    assert_eq!(member_names(&first), vec!["alpha"]);

    // 写者 B：同样拿着 revision 0 的快照，但它晚了一步。
    let stale = archive
        .save(harness.manifest_with_member("alpha", 0, "beta"), 0)
        .await
        .expect("a stale save merges once and succeeds");

    // 磁盘优先：A 的成员保留，B 的成员被丢弃，版本在 A 的基础上再加一。
    assert_eq!(stale.revision, 2);
    assert_eq!(member_names(&stale), vec!["alpha"]);
    let reloaded = archive
        .load("alpha")
        .await
        .expect("the merged archive parses");
    assert_eq!(reloaded.revision, 2);
    assert_eq!(member_names(&reloaded), vec!["alpha"]);
}

#[tokio::test]
async fn a_version_conflict_between_read_and_write_is_retried_once() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let archive = harness.archive();
    let seeded = archive
        .save(harness.manifest("alpha", 0), 0)
        .await
        .expect("the first save creates the archive");
    assert_eq!(seeded.revision, 0);

    // 读与写之间被外部写了一次：第一次条件写会撞版本冲突，档案层应当重读、合并、再写一次。
    harness.fs.bump_before_replace();
    let stored = archive
        .save(harness.manifest_with_member("alpha", 0, "alpha"), 0)
        .await
        .expect("the retried write succeeds");

    assert_eq!(stored.revision, 1);
    // 两次写入：被冲突拒绝的那次 + 重试成功的那次。
    assert_eq!(harness.fs.write_calls(), 3);
    let reloaded = archive
        .load("alpha")
        .await
        .expect("the retried archive parses");
    assert_eq!(member_names(&reloaded), vec!["alpha"]);
}

#[tokio::test]
async fn a_failed_write_keeps_the_previous_archive_intact() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let archive = harness.archive();
    let seeded = archive
        .save(harness.manifest("alpha", 0), 0)
        .await
        .expect("the first save creates the archive");
    let before = harness.manifest_text("alpha");

    // 第二次写入被脚本化成 I/O 失败：旧档案必须原样留在磁盘上。
    harness.fs.fail_next_write(FsErrorCode::IoError);
    let error = archive
        .save(harness.manifest_with_member("alpha", 0, "alpha"), 0)
        .await
        .unwrap_err();

    assert!(
        matches!(error, AgentCoordinationError::Archive { .. }),
        "a write failure is reported as an archive failure: {error:?}"
    );
    assert_eq!(harness.manifest_text("alpha"), before);
    let reloaded = archive
        .load("alpha")
        .await
        .expect("the old archive still parses");
    assert_eq!(reloaded, seeded);
}

#[tokio::test]
async fn the_teams_root_and_mailbox_directories_are_created_on_demand() {
    let harness = TeamHarness::new();
    let root = harness.paths().root().to_path_buf();
    assert!(!root.exists(), "the harness starts without a teams root");

    // 根目录不存在时列表是空列表，不是错误。
    let listed = harness
        .archive()
        .list()
        .await
        .expect("a missing root is not an error");
    assert!(listed.is_empty());

    harness.paths().ensure_root().expect("the root is created");
    assert!(root.is_dir());

    let mailbox = harness.paths().mailbox_dir("alpha", "explorer");
    assert!(!mailbox.exists());
    harness
        .paths()
        .ensure_mailbox_dir("alpha", "explorer")
        .expect("the mailbox directory is created");
    assert!(mailbox.is_dir(), "the recipient directory is created");
    assert!(
        harness.paths().team_dir("alpha").is_dir(),
        "the team directory comes with the recipient directory"
    );
}

#[tokio::test]
async fn the_first_save_creates_the_team_directory() {
    // 裁决 53：`save` 在写之前建出 `{root}/<team>`（第三个 `std::fs` 允许点）。因此首次建队
    // 不需要调用方先建目录——连根目录都可以不存在。
    let harness = TeamHarness::new();
    let root = harness.paths().root().to_path_buf();
    assert!(!root.exists(), "the harness starts without a teams root");
    assert!(!harness.paths().team_dir("fresh").exists());

    let stored = harness
        .archive()
        .save(harness.manifest("fresh", 0), 0)
        .await
        .expect("the first save creates the team directory on demand");

    assert_eq!(stored.revision, 0);
    assert!(
        harness.paths().team_dir("fresh").is_dir(),
        "the team directory is created by the write"
    );
    assert!(
        harness.paths().manifest_path("fresh").is_file(),
        "the manifest is published inside it"
    );
    let reloaded = harness
        .archive()
        .load("fresh")
        .await
        .expect("the fresh archive parses");
    assert_eq!(reloaded.name, "fresh");

    // 读取不建目录：一份不存在的档案仍然是"团队不存在"，而不是"有一支空团队"。
    assert!(matches!(
        harness.archive().load("ghost").await.unwrap_err(),
        AgentCoordinationError::TeamNotFound { .. }
    ));
    assert!(
        !harness.paths().team_dir("ghost").exists(),
        "reading must not create directories"
    );
}

#[tokio::test]
async fn a_positive_expectation_for_a_deleted_archive_is_not_found() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let error = harness
        .archive()
        .save(harness.manifest("alpha", 3), 3)
        .await
        .unwrap_err();

    assert!(
        matches!(error, AgentCoordinationError::TeamNotFound { .. }),
        "rewriting a deleted archive would forge history: {error:?}"
    );
}

#[tokio::test]
async fn listing_reads_every_parseable_archive_and_skips_corrupt_ones() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    harness.create_team("broken");
    harness.create_team("gamma");
    let archive = harness.archive();

    for (name, revision) in [("alpha", 0), ("gamma", 0)] {
        archive
            .save(harness.manifest(name, revision), revision)
            .await
            .expect("each parseable archive is written");
    }
    harness.write_manifest_raw("broken", "{not json");

    let mut listed: Vec<String> = archive
        .list()
        .await
        .expect("a corrupt archive does not fail the listing")
        .into_iter()
        .map(|manifest| manifest.name)
        .collect();
    listed.sort();

    assert_eq!(
        listed,
        vec!["alpha".to_owned(), "gamma".to_owned()],
        "the corrupt archive is skipped with a diagnostic"
    );
}

#[tokio::test]
async fn listing_skips_directory_names_that_are_not_one_segment() {
    // 根目录里的名字是磁盘上的既有数据，可能是任何东西：读路径只能跳过，不能因为别人的目录名
    // 就 panic（`manifest_path` 的断言只覆盖本进程自己拼的名字）。
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let archive = harness.archive();
    archive
        .save(harness.manifest("alpha", 0), 0)
        .await
        .expect("the parseable archive is written");
    let weird = harness.paths().root().join("a..b");
    std::fs::create_dir_all(&weird).expect("the temporary directory accepts the odd name");
    std::fs::write(
        weird.join("team.json"),
        serde_json::to_string(&harness.manifest("a..b", 0)).expect("the manifest serialises"),
    )
    .expect("the odd directory accepts a manifest");

    let listed = archive
        .list()
        .await
        .expect("a weird directory name does not fail the listing");

    assert_eq!(
        listed
            .iter()
            .map(|manifest| manifest.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha"],
        "the odd directory is skipped with a diagnostic"
    );
}

#[tokio::test]
async fn deleting_a_team_removes_only_the_manifest() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let archive = harness.archive();
    archive
        .save(harness.manifest("alpha", 0), 0)
        .await
        .expect("the archive is written");

    archive
        .delete("alpha")
        .await
        .expect("the manifest is removed");

    assert!(
        !harness.paths().manifest_path("alpha").exists(),
        "the manifest is gone"
    );
    assert!(
        harness.paths().team_dir("alpha").is_dir(),
        "the team directory and the mailbox shards are left for the disband step"
    );
    assert!(matches!(
        archive.load("alpha").await.unwrap_err(),
        AgentCoordinationError::TeamNotFound { .. }
    ));

    let again = archive.delete("alpha").await.unwrap_err();
    assert!(
        matches!(again, AgentCoordinationError::TeamNotFound { .. }),
        "deleting a missing archive is not found, not a silent success: {again:?}"
    );
}
