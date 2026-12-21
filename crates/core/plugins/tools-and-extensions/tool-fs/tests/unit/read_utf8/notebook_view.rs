use super::*;
use serde_json::json;

fn view(text: &str) -> String {
    notebook_view(text).unwrap().0.content
}

#[test]
fn notebook_without_cells_is_not_a_notebook() {
    for text in ["", "not json", "{}", r#"{"cells": {}}"#, r#"{"meta": 1}"#] {
        assert!(
            notebook_view(text).is_err(),
            "{text:?} should not be a notebook"
        );
    }
}

#[test]
fn cells_are_wrapped_and_tagged() {
    let notebook = json!({
        "cells": [
            {"cell_type": "markdown", "id": "intro", "source": ["# Title\n", "text"]},
            {"cell_type": "code", "id": "run", "source": "print(1)", "outputs": []}
        ]
    });
    assert_eq!(
        view(&notebook.to_string()),
        "<cell id=\"intro\"><cell_type>markdown</cell_type># Title\ntext</cell id=\"intro\">\n\
         <cell id=\"run\">print(1)</cell id=\"run\">"
    );
}

#[test]
fn a_cell_without_id_is_numbered_and_code_in_other_languages_is_tagged() {
    let notebook = json!({
        "metadata": {"language_info": {"name": "scala"}},
        "cells": [
            {"cell_type": "code", "source": "1 + 1"},
            {"cell_type": "raw", "source": "note"}
        ]
    });
    assert_eq!(
        view(&notebook.to_string()),
        "<cell id=\"cell-0\"><language>scala</language>1 + 1</cell id=\"cell-0\">\n\
         <cell id=\"cell-1\"><cell_type>raw</cell_type>note</cell id=\"cell-1\">"
    );
}

#[test]
fn outputs_follow_their_cell() {
    let notebook = json!({
        "cells": [
            {
                "cell_type": "code",
                "id": "c",
                "source": "1",
                "outputs": [
                    {"output_type": "stream", "text": ["a\n", "b"]},
                    {"output_type": "execute_result", "data": {"text/plain": "2"}},
                    {"output_type": "error", "ename": "ValueError", "evalue": "bad", "traceback": ["t1", "t2"]}
                ]
            }
        ]
    });
    assert_eq!(
        view(&notebook.to_string()),
        "<cell id=\"c\">1</cell id=\"c\">\n\
         a\nb\n\
         2\n\
         ValueError: bad\nt1\nt2"
    );
}

#[test]
fn an_image_output_is_replaced_by_a_note() {
    let notebook = json!({
        "cells": [{
            "cell_type": "code",
            "id": "c",
            "source": "plot()",
            "outputs": [{
                "output_type": "display_data",
                "data": {"image/png": "iVBORw0KGgo=", "text/plain": "<Figure>"}
            }]
        }]
    });
    assert_eq!(
        view(&notebook.to_string()),
        "<cell id=\"c\">plot()</cell id=\"c\">\n\
         <Figure>\n\
         [image image/png omitted]"
    );
}

#[test]
fn large_outputs_are_replaced_by_a_hint() {
    let big = "x".repeat(10_001);
    let notebook = json!({
        "cells": [{"cell_type": "code", "id": "c", "source": "1", "outputs": [
            {"output_type": "stream", "text": big}
        ]}]
    });
    assert_eq!(
        view(&notebook.to_string()),
        "<cell id=\"c\">1</cell id=\"c\">\n\
         Outputs are too large to include. Use Bash with: cat <notebook_path> | jq '.cells[0].outputs'"
    );
}

#[test]
fn one_long_output_is_cut_before_the_large_output_check() {
    let long = "a\n".repeat(20_000);
    let notebook = json!({
        "cells": [{"cell_type": "code", "id": "c", "source": "1", "outputs": [
            {"output_type": "stream", "text": long}
        ]}]
    });
    let content = view(&notebook.to_string());
    // 20_000 lines is 40_000 chars, so the output is cut at 30_000; the cut
    // output is still above the per-cell threshold and becomes the hint.
    assert!(
        content.contains("Outputs are too large to include"),
        "{content}"
    );
}

#[test]
fn clip_keeps_the_head_and_reports_the_dropped_lines() {
    // 30_000 chars of one line, then three more lines that are all dropped.
    let long = format!("{}\nsecond\nthird\nfourth", "a".repeat(MAX_OUTPUT_LENGTH));
    let cut = clip(long);
    assert!(cut.starts_with(&"a".repeat(100)), "{cut}");
    assert!(cut.ends_with("\n\n... [4 lines truncated] ..."), "{cut}");
    assert!(!cut.contains("second"));
}

#[test]
fn a_short_output_is_not_cut() {
    let text = "b\n".repeat(MAX_OUTPUT_LENGTH / 2);
    assert_eq!(clip(text.clone()), text);
}
