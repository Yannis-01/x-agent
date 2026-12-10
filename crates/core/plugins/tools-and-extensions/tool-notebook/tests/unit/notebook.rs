use super::*;
use serde_json::json;

fn document() -> Value {
    json!({
        "cells": [
            {"cell_type":"code","id":"first","source":"print(1)","metadata":{},"execution_count":1,"outputs":[{"name":"stdout","text":["1\n"],"output_type":"stream"}]},
            {"cell_type":"markdown","id":"second","source":"# Title","metadata":{}}
        ],
        "metadata": {"kernelspec": {"name": "python3"}},
        "nbformat": 4,
        "nbformat_minor": 5
    })
}

#[test]
fn replace_resets_the_execution_record_of_a_code_cell() {
    let mut doc = document();
    let (index, id) = apply_edit(
        &mut doc,
        Some("first"),
        NotebookEditMode::Replace,
        Some("print(2)"),
        None,
    )
    .unwrap();
    assert_eq!(index, 0);
    assert_eq!(id.as_deref(), Some("first"));
    let cell = &doc["cells"][0];
    assert_eq!(cell["source"], json!("print(2)"));
    assert_eq!(cell["execution_count"], Value::Null);
    assert_eq!(cell["outputs"], json!([]));
    // Markdown cells keep their shape; only the source changes.
    let mut doc = document();
    apply_edit(
        &mut doc,
        Some("second"),
        NotebookEditMode::Replace,
        Some("# New"),
        None,
    )
    .unwrap();
    assert_eq!(doc["cells"][1]["source"], json!("# New"));
    assert!(doc["cells"][1].get("outputs").is_none());
}

#[test]
fn cell_id_wins_over_a_numeric_index_and_unknown_ids_fail() {
    let mut doc = document();
    doc["cells"][1]["id"] = json!("cell-0");
    let (index, _) = apply_edit(
        &mut doc,
        Some("cell-0"),
        NotebookEditMode::Replace,
        Some("x"),
        None,
    )
    .unwrap();
    assert_eq!(index, 1, "the real cell id must win over the index");
    assert_eq!(doc["cells"][1]["source"], json!("x"));
    assert_eq!(doc["cells"][0]["source"], json!("print(1)"));

    let mut doc = document();
    let error = apply_edit(
        &mut doc,
        Some("missing"),
        NotebookEditMode::Replace,
        Some("x"),
        None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("not found"), "{error}");
    let error = apply_edit(
        &mut doc,
        Some("cell-9"),
        NotebookEditMode::Replace,
        Some("x"),
        None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("not found"), "{error}");
}

#[test]
fn insert_adds_a_cell_after_the_addressed_one() {
    let mut doc = document();
    let (index, id) = apply_edit(
        &mut doc,
        Some("first"),
        NotebookEditMode::Insert,
        Some("print(3)"),
        Some(NotebookCellType::Code),
    )
    .unwrap();
    assert_eq!(index, 1);
    assert!(id.is_none(), "this assembly does not mint nbformat ids");
    let cell = &doc["cells"][1];
    assert_eq!(cell["cell_type"], json!("code"));
    assert_eq!(cell["source"], json!("print(3)"));
    assert_eq!(cell["execution_count"], Value::Null);
    assert_eq!(cell["outputs"], json!([]));
    assert_eq!(doc["cells"].as_array().unwrap().len(), 3);

    let mut doc = document();
    apply_edit(
        &mut doc,
        None,
        NotebookEditMode::Insert,
        Some("# Top"),
        Some(NotebookCellType::Markdown),
    )
    .unwrap();
    assert_eq!(doc["cells"][0]["cell_type"], json!("markdown"));
    assert_eq!(doc["cells"][0]["source"], json!("# Top"));
    assert!(doc["cells"][0].get("outputs").is_none());
    assert!(doc["cells"][0].get("execution_count").is_none());
}

#[test]
fn delete_removes_only_the_addressed_cell_and_replace_past_the_end_inserts() {
    let mut doc = document();
    apply_edit(
        &mut doc,
        Some("second"),
        NotebookEditMode::Delete,
        None,
        None,
    )
    .unwrap();
    assert_eq!(doc["cells"].as_array().unwrap().len(), 1);
    assert_eq!(doc["cells"][0]["id"], json!("first"));

    // No cell carries the id "cell-2", so the numeric index is used; index 2
    // equals the cell count, so replace becomes an append.
    let mut doc = document();
    apply_edit(
        &mut doc,
        Some("cell-2"),
        NotebookEditMode::Replace,
        Some("tail"),
        Some(NotebookCellType::Markdown),
    )
    .unwrap();
    assert_eq!(doc["cells"].as_array().unwrap().len(), 3);
    assert_eq!(doc["cells"][2]["cell_type"], json!("markdown"));
    assert_eq!(doc["cells"][2]["source"], json!("tail"));

    // A numeric index one past the end is still an addressing error for delete.
    let mut doc = document();
    assert!(
        apply_edit(
            &mut doc,
            Some("cell-2"),
            NotebookEditMode::Delete,
            None,
            None
        )
        .is_err()
    );
}

#[test]
fn a_document_without_a_cells_array_is_rejected() {
    assert!(parse_document("{\"metadata\":{}}").is_err());
    assert!(parse_document("not json").is_err());
    assert!(parse_document("{\"cells\":[]}").is_ok());
}

#[test]
fn rendering_uses_one_space_indent_and_a_trailing_newline() {
    let text = render(&json!({"cells": [{"id": "a"}], "nbformat": 4})).unwrap();
    assert_eq!(
        text,
        "{\n \"cells\": [\n  {\n   \"id\": \"a\"\n  }\n ],\n \"nbformat\": 4\n}\n"
    );
    assert_eq!(preserve_line_endings("a\r\nb", "a\nb"), "a\r\nb");
    assert_eq!(preserve_line_endings("a\nb", "a\nb"), "a\nb");
}

#[test]
fn effective_input_keeps_its_normalized_path_lf_text_and_explicit_mode() {
    let options = NotebookEditOptions::new(std::path::PathBuf::from(if cfg!(windows) {
        "C:\\work"
    } else {
        "/work"
    }));
    let effective = rewrite(
        json!({"notebook_path": "nb.ipynb", "new_source": "a\r\nb", "mode": "insert", "cell_type": "code"}),
        &options,
    )
    .unwrap();
    assert!(
        effective["notebook_path"]
            .as_str()
            .unwrap()
            .ends_with("nb.ipynb")
    );
    assert_eq!(effective["new_source"], json!("a\nb"));
    assert_eq!(effective["mode"], json!("insert"));
    assert_eq!(validate_effective(&effective), Ok(()));

    let rejected = rewrite(
        json!({"notebook_path": "nb.ipynb", "mode": "insert"}),
        &options,
    );
    assert!(rejected.is_err(), "insert without cell_type must fail");
    let rejected = rewrite(json!({"notebook_path": "nb.ipynb"}), &options);
    assert!(rejected.is_err(), "replace without new_source must fail");
    let rejected = rewrite(
        json!({"notebook_path": "nb.ipynb", "mode": "delete"}),
        &options,
    );
    assert!(
        rejected.is_ok(),
        "delete needs neither source nor cell_type"
    );
    assert_eq!(
        validate_effective(
            &json!({"notebook_path": "C:\\work\\nb.ipynb", "new_source": "a\r\nb", "mode": "replace"})
        ),
        Err(invalid(
            "effective NotebookEdit input must retain its normalized path, LF text and mode"
        ))
    );
}

#[test]
fn grants_allow_only_roots_that_are_not_denied() {
    let root = std::path::PathBuf::from(if cfg!(windows) { "C:\\work" } else { "/work" });
    let outside = std::path::PathBuf::from(if cfg!(windows) { "C:\\other" } else { "/other" });
    let mut options = NotebookEditOptions::new(root.clone());
    options.allowed = vec![root.clone()];
    assert!(grants(&options, &root.join("nb.ipynb")));
    assert!(!grants(&options, &outside.join("nb.ipynb")));
    options.denied = vec![root.join("secret")];
    assert!(!grants(&options, &root.join("secret").join("nb.ipynb")));
    assert!(grants(&options, &root.join("nb.ipynb")));
    assert!(options.validate().is_ok());
    options.cancellation_poll = Duration::ZERO;
    assert!(options.validate().is_err());
}
