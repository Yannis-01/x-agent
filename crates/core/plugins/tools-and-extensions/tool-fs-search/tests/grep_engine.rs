#[path = "support/directory.rs"]
#[allow(dead_code)]
mod directory;
#[path = "support/runtime.rs"]
mod runtime_support;
#[path = "support/grep_engine.rs"]
mod support;
use codeagent_plugin_tool_fs_search::*;
use support::*;

#[tokio::test]
async fn real_rg_three_modes_keep_count_as_matched_lines_and_observe_files() {
    let f = Fixture::new().await;
    let file = f.file("main/quote' 用户.txt", "hit hit\nquiet\nhit\n");
    match f
        .run(f.query(file.clone(), GrepMode::Content(GrepPage::default())))
        .await
        .unwrap()
    {
        GrepEngineOutput::Content { lines, truncated } => {
            assert!(!truncated);
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0].line_number, 1);
            assert_eq!(lines[0].text, "hit hit");
            assert_eq!(lines[1].line_number, 3);
            assert_eq!(lines[0].path, file);
        }
        _ => panic!("wrong mode"),
    }
    match f
        .run(f.query(file.clone(), GrepMode::Count(GrepPage::default())))
        .await
        .unwrap()
    {
        GrepEngineOutput::Count {
            files,
            total_matches,
            matched_files,
            truncated: _,
        } => {
            assert_eq!(total_matches, 2);
            assert_eq!(matched_files, 1);
            assert_eq!(files[0].matched_lines, 2);
        }
        _ => panic!("wrong mode"),
    }
    match f
        .run(f.query(
            file.clone(),
            GrepMode::FilesWithMatches(GrepPage::default()),
        ))
        .await
        .unwrap()
    {
        GrepEngineOutput::Files { paths, truncated } => {
            assert_eq!(paths, [file]);
            assert!(!truncated);
        }
        _ => panic!("wrong files mode"),
    }
    assert_eq!(f.kia.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    f.close().await;
}
#[tokio::test]
async fn content_and_count_remove_controlled_file_names_contents_and_statistics_after_local_paging()
{
    let f = Fixture::new().await;
    let a = f.file("external/a.txt", "hit SECRET hit\nhit\n");
    f.protect(&a);
    let b = f.file("external/b.txt", "hit PUBLIC\n");
    match f
        .run(f.query(
            f.root.path().join("external"),
            GrepMode::Content(GrepPage::default()),
        ))
        .await
        .unwrap()
    {
        GrepEngineOutput::Content { lines, .. } => {
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].path, b);
            assert_eq!(lines[0].text, "hit PUBLIC");
        }
        _ => panic!(),
    }
    match f
        .run(f.query(
            f.root.path().join("external"),
            GrepMode::Count(GrepPage::default()),
        ))
        .await
        .unwrap()
    {
        GrepEngineOutput::Count {
            files,
            total_matches,
            matched_files,
            ..
        } => {
            assert_eq!(total_matches, 1);
            assert_eq!(matched_files, 1);
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path, b);
        }
        _ => panic!(),
    }
    match f
        .run(f.query(
            f.root.path().join("external"),
            GrepMode::Count(GrepPage {
                head_limit: 1,
                offset: 0,
            }),
        ))
        .await
        .unwrap()
    {
        GrepEngineOutput::Count {
            files,
            total_matches,
            matched_files,
            truncated,
        } => {
            assert!(files.is_empty());
            assert_eq!((total_matches, matched_files), (0, 0));
            assert!(truncated);
        }
        _ => panic!(),
    }
    match f
        .run(f.query(
            f.root.path().join("external"),
            GrepMode::Count(GrepPage {
                head_limit: 1,
                offset: 1,
            }),
        ))
        .await
        .unwrap()
    {
        GrepEngineOutput::Count {
            files,
            total_matches,
            ..
        } => {
            assert_eq!(files[0].path, b);
            assert_eq!(total_matches, 1);
        }
        _ => panic!(),
    }
    f.close().await;
}
#[tokio::test]
async fn main_cwd_exemption_and_fifty_file_sampling_are_not_expanded_by_the_model_root() {
    let f = Fixture::new().await;
    let local = f.file("main/local.txt", "hit\n");
    f.protect(&local);
    assert!(matches!(
        f.run(f.query(local, GrepMode::Count(GrepPage::default())))
            .await
            .unwrap(),
        GrepEngineOutput::Count {
            total_matches: 1,
            ..
        }
    ));
    for index in 0..51 {
        let file = f.file(&format!("extra/{index:02}.txt"), "hit\n");
        f.protect(&file);
    }
    match f
        .run(f.query(
            f.root.path().join("extra"),
            GrepMode::Count(GrepPage {
                head_limit: 0,
                offset: 0,
            }),
        ))
        .await
        .unwrap()
    {
        GrepEngineOutput::Count {
            files,
            total_matches,
            matched_files,
            ..
        } => {
            assert_eq!(files.len(), 1);
            assert_eq!((total_matches, matched_files), (1, 1));
            assert!(files[0].path.ends_with("50.txt"));
        }
        _ => panic!(),
    }
    assert_eq!(f.kia.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    f.close().await;
}
