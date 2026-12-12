//! Pure request rendering and reply parsing.

use crate::{ResponseShape, SearchHit, extract_hits, extract_summary, is_http_url};
use serde_json::json;

fn fields(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn locate_follows_the_configured_path_to_the_array() {
    let reply = json!({"data": {"results": [{"url": "https://example.com"}]}});
    let shape = ResponseShape::new(["data", "results"]).unwrap();
    assert!(shape.is_explicit());
    assert_eq!(shape.candidates(&reply).len(), 1);
    assert_eq!(shape.candidates(&reply)[0].len(), 1);
    assert!(
        ResponseShape::new(["data", "missing"])
            .unwrap()
            .candidates(&reply)
            .is_empty()
    );
    assert!(ResponseShape::new(Vec::<String>::new()).is_err());
}

#[test]
fn detect_searches_common_result_keys_and_stops_at_the_depth_bound() {
    let direct = json!({"hits": [{"url": "https://example.com/a"}]});
    assert_eq!(ResponseShape::detect().candidates(&direct).len(), 1);

    let nested = json!({"data": {"result": {"webpages": [{"url": "https://example.com/b"}]}}});
    let found = ResponseShape::detect().candidates(&nested);
    assert_eq!(found.len(), 1, "the search descends through object keys");
    assert_eq!(found[0].len(), 1);

    let deeper = json!({"a": {"b": {"c": {"d": {"results": []}}}}});
    assert!(
        ResponseShape::detect().candidates(&deeper).is_empty(),
        "keys outside the common set are not searched"
    );

    let unrelated = json!({"answers": [{"text": "no links here"}]});
    assert!(ResponseShape::detect().candidates(&unrelated).is_empty());
    assert!(!ResponseShape::detect().is_explicit());
}

#[test]
fn hits_without_an_http_url_are_skipped_and_fields_fall_back_in_order() {
    let hits = vec![
        json!({"link": "https://example.com/a", "name": "A", "description": "da", "rawContent": "ra"}),
        json!({"url": "ftp://example.com/b", "title": "B"}),
        json!({"title": "C"}),
        json!({"url": "https://example.com/c", "title": "  ", "snippet": "sc", "content": "rc", "date": "2026-01-02"}),
    ];
    let found = extract_hits(
        &hits,
        &fields(&["url", "link", "href"]),
        &fields(&["title", "name"]),
        &fields(&["snippet", "description"]),
        &fields(&["rawContent", "content"]),
        &fields(&["date"]),
    );
    assert_eq!(
        found,
        vec![
            SearchHit {
                url: "https://example.com/a".into(),
                title: Some("A".into()),
                snippet: Some("da".into()),
                summary: Some("ra".into()),
                published_at: None,
            },
            SearchHit {
                url: "https://example.com/c".into(),
                title: None,
                snippet: Some("sc".into()),
                summary: Some("rc".into()),
                published_at: Some("2026-01-02".into()),
            },
        ]
    );
}

#[test]
fn summary_follows_the_first_path_that_resolves() {
    let reply = json!({"answer": "", "data": {"summary": "s"}});
    assert_eq!(
        extract_summary(&reply, &fields(&["answer", "data.summary"])),
        Some("s".into())
    );
    assert_eq!(extract_summary(&reply, &fields(&["missing"])), None);
    assert!(is_http_url("https://example.com"));
    assert!(!is_http_url("example.com"));
    assert!(!is_http_url("ftp://example.com"));
}
