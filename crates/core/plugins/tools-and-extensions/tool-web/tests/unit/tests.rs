//! Presentation tests for the web tools: HTML conversion, bounded output and
//! the standing notices.

use crate::{EXTERNAL_CONTENT_NOTICE, render_fetch_output, render_search_output};
use web_contracts::{WebFetchBody, WebFetchResult, WebSearchResult, WebSearchSource};

fn fetched(body: WebFetchBody) -> WebFetchResult {
    WebFetchResult {
        url: "https://example.com/page".into(),
        status_code: 200,
        body,
        truncated: false,
    }
}

#[test]
fn html_is_converted_to_markdown_without_active_markup() {
    let html = "<html><head><title>t</title><script>alert(1)</script><style>p{}</style></head>\
        <body><h1>Hello</h1><p>World <a href=\"https://example.com/a\">link</a></p>\
        <script>alert(2)</script></body></html>";
    let rendered = render_fetch_output(
        &fetched(WebFetchBody::Html {
            content: html.into(),
        }),
        100_000,
    );
    assert!(
        rendered
            .text
            .starts_with("Fetched https://example.com/page (HTTP 200)")
    );
    assert!(rendered.text.contains(EXTERNAL_CONTENT_NOTICE));
    assert!(rendered.text.contains("# Hello"));
    assert!(rendered.text.contains("[link](https://example.com/a)"));
    assert!(
        !rendered.text.contains("alert("),
        "active markup must not reach the model"
    );
}

#[test]
fn deeply_nested_html_is_omitted_instead_of_converted() {
    let mut html = String::new();
    for _ in 0..600 {
        html.push_str("<div>");
    }
    let rendered = render_fetch_output(&fetched(WebFetchBody::Html { content: html }), 100_000);
    assert!(
        rendered
            .text
            .contains("[HTML content omitted: unable to convert safely.]")
    );
    assert!(!rendered.text.contains("<div>"));
}

#[test]
fn text_body_passes_through_and_reports_truncation() {
    let body = "abc".repeat(10);
    let rendered = render_fetch_output(
        &fetched(WebFetchBody::Text {
            content: body.clone(),
        }),
        100_000,
    );
    assert!(rendered.text.contains(&"abc".repeat(10)));
    assert!(!rendered.truncated);

    let rendered = render_fetch_output(
        &fetched(WebFetchBody::Text {
            content: body.clone(),
        }),
        100,
    );
    assert!(rendered.truncated);
    assert!(rendered.text.contains("(Content truncated."));
}

#[test]
fn provider_truncation_flag_is_carried_through() {
    let mut result = fetched(WebFetchBody::Text {
        content: "x".into(),
    });
    result.truncated = true;
    let rendered = render_fetch_output(&result, 100_000);
    assert!(rendered.truncated);
    assert!(rendered.text.contains("(Content truncated."));
}

#[test]
fn search_output_lists_sources_and_asks_for_citations() {
    let result = WebSearchResult {
        content: Some("Provider answer".into()),
        sources: vec![
            WebSearchSource {
                url: "https://example.com/1".into(),
                title: Some("First".into()),
                snippet: Some("snip".into()),
                summary: Some("sum".into()),
                published_at: Some("2026-01-01".into()),
            },
            WebSearchSource {
                url: "https://example.org/2".into(),
                title: None,
                snippet: None,
                summary: None,
                published_at: None,
            },
        ],
        truncated: false,
    };
    let text = render_search_output(&result);
    assert!(text.contains("Provider answer"));
    assert!(text.contains("- [First](https://example.com/1) - sum (2026-01-01)"));
    assert!(text.contains("- [example.org](https://example.org/2)"));
    assert!(text.ends_with("Cite the relevant URLs above as markdown links in your answer."));
}

#[test]
fn search_output_without_sources_says_so() {
    let result = WebSearchResult {
        content: None,
        sources: Vec::new(),
        truncated: false,
    };
    let text = render_search_output(&result);
    assert!(text.contains("No results found."));
}
