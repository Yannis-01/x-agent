use super::*;

fn chunks(parts: Vec<String>) -> FsTextStream {
    Box::pin(futures_util::stream::iter(parts.into_iter().map(Ok)))
}

#[tokio::test]
async fn streaming_pages_span_chunks_and_detect_another_line() {
    let view = line_view(
        chunks(vec![
            "skip".into(),
            "\n中".into(),
            "文\n".into(),
            "tail".into(),
        ]),
        2,
        1,
    )
    .await
    .unwrap();
    assert_eq!(view.content, "2\t中文\n");
    assert_eq!(view.next_offset, 3);
    assert!(view.has_more);
    let last = line_view(chunks(vec!["line\npar".into(), "tial".into()]), 2, 1)
        .await
        .unwrap();
    assert_eq!(last.content, "2\tpartial");
    assert!(!last.has_more);
}

#[tokio::test]
async fn oversized_line_can_be_skipped_without_consuming_the_page_budget() {
    let parts = vec!["a".repeat(READ_BYTE_LIMIT), "\nend".into()];
    let oversized = line_view(chunks(parts.clone()), 1, 1).await.unwrap();
    assert!(oversized.oversized_line && oversized.byte_truncated && oversized.has_more);
    assert_eq!(oversized.lines_read, 0);
    let next = line_view(chunks(parts), 2, 1).await.unwrap();
    assert_eq!(next.content, "2\tend");
}
