use super::*;

fn entry(name: &str, description: &str, hint: Option<&str>) -> IndexEntry {
    IndexEntry {
        name: name.to_owned(),
        description: description.to_owned(),
        search_hint: hint.map(str::to_owned),
        schema: serde_json::json!({"type":"object","properties":{name:{"type":"string"}}}),
        schema_text: format!(
            "{{\"type\":\"object\",\"properties\":{{\"{name}\":{{\"type\":\"string\"}}}}}}"
        ),
    }
}

fn index() -> ToolIndex {
    ToolIndex::new(vec![
        entry(
            "ReadFile",
            "Read a file from disk",
            Some("file contents read"),
        ),
        entry(
            "WriteFile",
            "Write text to a file",
            Some("persist file contents"),
        ),
        entry(
            "mcp__github__create_issue",
            "Create an issue on GitHub",
            Some("issue tracker pull request"),
        ),
        entry(
            "CronCreate",
            "Schedule a recurring job",
            Some("schedule cron timer"),
        ),
        entry("NotebookEdit", "Edit a notebook cell", None),
    ])
}

fn names(hits: &[Hit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.name.as_str()).collect()
}

#[test]
fn tokenize_splits_camel_case_mcp_segments_and_cjk() {
    assert_eq!(
        tokenize("ReadFile mcp__github__create_issue"),
        ["read", "file", "mcp", "github", "create", "issue"]
    );
    assert_eq!(tokenize("读取 文件"), ["读", "取", "文", "件"]);
}

#[test]
fn select_and_discover_return_the_exact_tool() {
    let index = index();
    assert_eq!(
        names(&index.search("select:CronCreate", DEFAULT_MIN_SCORE, 5)),
        ["CronCreate"]
    );
    assert_eq!(
        names(&index.search("discover:NotebookEdit", DEFAULT_MIN_SCORE, 5)),
        ["NotebookEdit"]
    );
    assert!(
        index
            .search("select:Missing", DEFAULT_MIN_SCORE, 5)
            .is_empty()
    );
}

#[test]
fn exact_name_and_mcp_prefix_take_the_fast_path_floor() {
    let index = index();
    let hits = index.search("CronCreate", DEFAULT_MIN_SCORE, 5);
    assert_eq!(names(&hits)[0], "CronCreate", "the exact match ranks first");
    assert!(hits[0].score >= EXACT_MATCH_FLOOR);

    let hits = index.search("mcp__github", DEFAULT_MIN_SCORE, 5);
    assert_eq!(names(&hits), ["mcp__github__create_issue"]);
    assert!(hits[0].score >= EXACT_MATCH_FLOOR);
}

#[test]
fn keyword_search_ranks_name_and_hint_over_description_and_sorts_ties_by_name() {
    let index = ToolIndex::new(vec![
        entry("Zeta", "file contents", None),
        entry("Alpha", "file contents", None),
        entry("FileReader", "unrelated text", None),
    ]);
    let hits = index.search("file", DEFAULT_MIN_SCORE, 5);
    assert_eq!(names(&hits)[0], "FileReader", "name weight 3.0 wins");
    assert_eq!(names(&hits)[1..], ["Alpha", "Zeta"], "ties sort by name");

    let hinted = ToolIndex::new(vec![
        entry("Plain", "file contents", None),
        entry("Hinted", "unrelated", Some("file contents")),
    ]);
    let hits = hinted.search("file", DEFAULT_MIN_SCORE, 5);
    assert_eq!(
        names(&hits)[0],
        "Hinted",
        "hint weight 2.5 beats description 1.0"
    );
}

#[test]
fn required_terms_filter_and_min_score_and_max_results_apply() {
    let index = index();
    let hits = index.search("file +write", DEFAULT_MIN_SCORE, 5);
    assert_eq!(names(&hits), ["WriteFile"]);
    assert!(
        index
            .search("file +nothingmatches", DEFAULT_MIN_SCORE, 5)
            .is_empty()
    );

    let limited = index.search("file", DEFAULT_MIN_SCORE, 1);
    assert_eq!(limited.len(), 1);
    assert!(
        index.search("file", 0.99, 5).is_empty(),
        "min score filters"
    );
}

#[test]
fn cjk_query_without_a_cjk_match_scores_zero() {
    let index = ToolIndex::new(vec![
        entry("Ascii", "english only", None),
        entry("Editor", "编辑 笔记本 单元格", None),
    ]);
    let hits = index.search("编辑", DEFAULT_MIN_SCORE, 5);
    assert_eq!(names(&hits), ["Editor"]);
}
