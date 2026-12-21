use crate::search::{DEFAULT_TOP_K, Document, Index, Outcome, post_stem, search, tokenize};

fn documents() -> Vec<Document> {
    vec![
        Document {
            name: "code-review".into(),
            description: "Review a change before it is merged.".into(),
            when_to_use: Some("Use when the user asks to review code or a pull request.".into()),
        },
        Document {
            name: "pdf".into(),
            description: "Generate PDF documents from Markdown.".into(),
            when_to_use: Some("Use for PDF generation or export.".into()),
        },
        Document {
            name: "deploy".into(),
            description: "部署应用到生产环境。".into(),
            when_to_use: None,
        },
        Document {
            name: "count".into(),
            description: "测试用技能：让模型回复 1 到 5 这五个数字。".into(),
            when_to_use: None,
        },
        // The keyword appears in the description only, never in the name.
        Document {
            name: "audit-log".into(),
            description: "Review the audit log for suspicious entries.".into(),
            when_to_use: None,
        },
    ]
}

#[test]
fn english_is_split_into_words_and_chinese_into_bigrams() {
    assert_eq!(tokenize("PDF generation"), ["pdf", "generation"]);
    assert_eq!(tokenize("部署应用"), ["部署", "署应", "应用"]);
    assert_eq!(tokenize("码"), ["码"]);
    assert_eq!(tokenize("Read, then write."), ["read", "then", "writ"]);
}

#[test]
fn stemming_strips_ment_and_a_trailing_e() {
    assert_eq!(post_stem("generate"), "generat");
    assert_eq!(post_stem("deployment"), "deploy");
    assert_eq!(post_stem("management"), "manag");
    assert_eq!(post_stem("e"), "e");
}

#[test]
fn a_name_match_outranks_a_description_match() {
    let hits = Index::build(documents()).search("review", DEFAULT_TOP_K);
    assert_eq!(hits[0].name, "code-review", "{hits:?}");
    assert!(hits[0].score > hits[1].score, "{hits:?}");
}

#[test]
fn a_chinese_query_finds_a_skill_described_in_english_through_synonyms() {
    let hits = Index::build(documents()).search("代码审查", DEFAULT_TOP_K);
    assert_eq!(hits[0].name, "code-review", "{hits:?}");
    // And an English query finds the skill described in Chinese.
    let hits = Index::build(documents()).search("deploy", DEFAULT_TOP_K);
    assert_eq!(hits[0].name, "deploy", "{hits:?}");
}

#[test]
fn the_usage_hint_is_searched_too() {
    // "pull request" only appears in the usage hint of `code-review`.
    let hits = Index::build(documents()).search("pull request", DEFAULT_TOP_K);
    assert_eq!(hits[0].name, "code-review", "{hits:?}");
}

#[test]
fn top_k_limits_the_number_of_hits() {
    let hits = Index::build(documents()).search("the", 2);
    assert!(hits.len() <= 2, "{hits:?}");
}

#[test]
fn select_names_a_document_directly() {
    let hits = Index::build(documents()).search("select:pdf", DEFAULT_TOP_K);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "pdf");
    assert_eq!(hits[0].score, 100);
    // An unknown name is reported as no match, like any empty search.
    assert!(
        Index::build(documents())
            .search("select:missing", DEFAULT_TOP_K)
            .is_empty()
    );
}

#[test]
fn an_unrelated_query_matches_nothing() {
    assert!(
        Index::build(documents())
            .search("xylophone", DEFAULT_TOP_K)
            .is_empty()
    );
}

#[test]
fn the_text_differs_for_hits_no_hits_and_failure() {
    let found = search(&documents(), "pdf", DEFAULT_TOP_K);
    let text = found.render();
    assert!(text.starts_with("Found 1 matching skill(s):\n"), "{text}");
    assert!(
        text.contains("- pdf: Generate PDF documents from Markdown.\n"),
        "{text}"
    );
    assert!(text.contains("Call the Skill tool"), "{text}");

    let none = search(&documents(), "xylophone", DEFAULT_TOP_K);
    assert_eq!(none.render(), "No matching skills found.");
    assert!(!none.found);

    let failed = Outcome {
        error: Some("index unavailable".to_owned()),
        ..Outcome::empty_query()
    };
    assert_eq!(failed.render(), "Search failed: index unavailable");
    assert_ne!(failed.render(), none.render());
}

#[test]
fn the_output_structure_matches_the_design() {
    let outcome = search(&documents(), "pdf", DEFAULT_TOP_K);
    let value = outcome.to_json();
    assert_eq!(value["success"], true);
    assert_eq!(value["found"], true);
    assert_eq!(value["skills"][0]["name"], "pdf");
    assert_eq!(
        value["skills"][0]["description"],
        "Generate PDF documents from Markdown."
    );
    assert!(
        value["skills"][0].get("score").is_none(),
        "the score is not returned"
    );
    assert!(value["hint"].is_string());
    assert!(value["error"].is_null());
}
