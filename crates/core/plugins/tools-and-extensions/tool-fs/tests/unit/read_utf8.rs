use super::*;

fn chunks(parts: Vec<String>) -> FsTextStream {
    Box::pin(futures_util::stream::iter(parts.into_iter().map(Ok)))
}

/// Whether the byte cap applies, as it does when the caller passes no limit.
const WHOLE_FILE: bool = true;
const A_PAGE: bool = false;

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
        WHOLE_FILE,
    )
    .await
    .unwrap();
    assert_eq!(view.content, "2\t中文\n");
    assert_eq!(view.next_offset, 3);
    let last = line_view(
        chunks(vec!["line\npar".into(), "tial".into()]),
        2,
        1,
        WHOLE_FILE,
    )
    .await
    .unwrap();
    assert_eq!(last.content, "2\tpartial");
    // No trailing newline: the next page must start past the last line.
    assert_eq!(last.next_offset, 3);
}

#[tokio::test]
async fn an_oversized_file_is_refused_instead_of_cut_short() {
    let parts = vec!["a".repeat(READ_BYTE_LIMIT), "\nend".into()];
    match line_view(chunks(parts), 1, 1, WHOLE_FILE).await {
        Err(error) => assert!(matches!(error.code, FsErrorCode::TooLarge)),
        Ok(_) => panic!("an oversized file must be refused"),
    }
}

#[tokio::test]
async fn a_page_of_an_oversized_file_is_read_when_a_limit_is_given() {
    // Each line is well inside the cap, but the file is far above it.
    let parts = vec!["line\n".repeat(READ_BYTE_LIMIT / 5)];
    let view = line_view(chunks(parts), 50_000, 2, A_PAGE).await.unwrap();
    assert_eq!(view.content, "50000\tline\n50001\tline\n");
    assert_eq!(view.next_offset, 50002);
    assert_eq!(view.lines_read, 2);
}

#[tokio::test]
async fn an_empty_file_reports_that_it_is_empty() {
    let view = line_view(chunks(vec![]), 1, 10, WHOLE_FILE).await.unwrap();
    assert_eq!(
        view.content,
        "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>"
    );
    assert_eq!(view.lines_read, 0);
}

#[tokio::test]
async fn an_offset_past_the_end_reports_the_total_number_of_lines() {
    let view = line_view(
        chunks(vec!["one\n".into(), "two".into()]),
        5,
        10,
        WHOLE_FILE,
    )
    .await
    .unwrap();
    assert_eq!(
        view.content,
        "<system-reminder>Warning: the file exists but is shorter than the provided offset (5). The file has 2 lines.</system-reminder>"
    );
    assert_eq!(view.lines_read, 0);
}
