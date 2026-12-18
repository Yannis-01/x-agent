//! Cordis adapter acceptance for the NotebookEdit registration.
#[path = "support/fixture.rs"]
#[allow(dead_code)]
mod fixture;

use codeagent_plugin_tool_notebook::{
    NOTEBOOK_EDIT_TOOL_NAME, NotebookEditConfig, NotebookEditOptions, NotebookEditPlugin,
};
use fixture::*;
use serde_json::json;
use tool_execution_contracts::*;

fn options(f: &Fixture) -> NotebookEditOptions {
    NotebookEditOptions::new(f.main.clone())
}

async fn mount(f: &Fixture) -> cordis_plugin_sdk::FiberHandle {
    f.context
        .plugin(
            NotebookEditPlugin,
            NotebookEditConfig {
                scope: f.authority.root_scope(),
                registration: f.registration(),
                options: options(f),
            },
        )
        .await
        .unwrap()
}

fn notebook() -> serde_json::Value {
    json!({
        "cells": [
            {"cell_type":"code","id":"first","source":"print(1)","metadata":{},"execution_count":1,"outputs":[]},
            {"cell_type":"markdown","id":"second","source":"# Title","metadata":{}}
        ],
        "metadata": {"kernelspec": {"name": "python3"}},
        "nbformat": 4,
        "nbformat_minor": 5
    })
}

#[tokio::test]
async fn notebook_edit_factory_reports_its_logical_plugin_identity() {
    let factory = codeagent_plugin_tool_notebook::Factory;
    assert_eq!(factory.descriptor().plugin_id, "tool_notebook");
    assert_eq!(codeagent_plugin_tool_notebook::PLUGIN_ID, "tool_notebook");
}

#[tokio::test]
async fn replacing_a_cell_resets_its_execution_record() {
    let f = Fixture::new().await;
    let path = f.main.join("nb.ipynb");
    f.fs.insert(&path, &notebook().to_string());
    let owner = mount(&f).await;

    let invocation = f
        .invoke(call(
            NOTEBOOK_EDIT_TOOL_NAME,
            json!({"notebook_path": path, "cell_id": "first", "new_source": "print(2)"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    let structured = out.structured.as_ref().unwrap();
    assert_eq!(structured["committed"], true);
    assert_eq!(structured["edit_mode"], "replace");
    assert_eq!(structured["cell_id"], "first");
    let doc: serde_json::Value = serde_json::from_str(&f.fs.text(&path)).unwrap();
    assert_eq!(doc["cells"][0]["source"], json!("print(2)"));
    assert_eq!(doc["cells"][0]["execution_count"], serde_json::Value::Null);
    assert_eq!(doc["cells"][0]["outputs"], json!([]));
    assert_eq!(doc["cells"][1]["id"], json!("second"));
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn a_cell_id_address_wins_over_the_numeric_index_fallback() {
    let f = Fixture::new().await;
    let path = f.main.join("nb.ipynb");
    let mut doc = notebook();
    doc["cells"][1]["id"] = json!("cell-0");
    f.fs.insert(&path, &doc.to_string());
    let owner = mount(&f).await;

    f.invoke(call(
        NOTEBOOK_EDIT_TOOL_NAME,
        json!({"notebook_path": path, "cell_id": "cell-0", "new_source": "x"}),
    ))
    .await;
    let doc: serde_json::Value = serde_json::from_str(&f.fs.text(&path)).unwrap();
    assert_eq!(doc["cells"][1]["source"], json!("x"));
    assert_eq!(doc["cells"][0]["source"], json!("print(1)"));
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn an_unknown_cell_id_is_a_known_error_not_a_crash() {
    let f = Fixture::new().await;
    let path = f.main.join("nb.ipynb");
    f.fs.insert(&path, &notebook().to_string());
    let owner = mount(&f).await;

    let invocation = f
        .invoke(call(
            NOTEBOOK_EDIT_TOOL_NAME,
            json!({"notebook_path": path, "cell_id": "missing", "new_source": "x"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(out.is_error);
    assert_eq!(out.structured.as_ref().unwrap()["committed"], false);
    assert!(out.content.contains("not found"), "{}", out.content);
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn inserting_without_a_cell_type_is_rejected_before_execution() {
    let f = Fixture::new().await;
    let path = f.main.join("nb.ipynb");
    f.fs.insert(&path, &notebook().to_string());
    let owner = mount(&f).await;

    let invocation = f
        .invoke(call(
            NOTEBOOK_EDIT_TOOL_NAME,
            json!({"notebook_path": path, "mode": "insert", "new_source": "# New"}),
        ))
        .await;
    // The closed schema rejects the call before any tool body runs.
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::InvalidInput { .. })
    ));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&f.fs.text(&path)).unwrap()["cells"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn a_non_notebook_extension_is_rejected_and_the_file_is_untouched() {
    let f = Fixture::new().await;
    let path = f.main.join("notes.txt");
    f.fs.insert(&path, "plain");
    let owner = mount(&f).await;

    let invocation = f
        .invoke(call(
            NOTEBOOK_EDIT_TOOL_NAME,
            json!({"notebook_path": path, "new_source": "x"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(out.is_error);
    assert!(out.content.contains(".ipynb"), "{}", out.content);
    assert_eq!(f.fs.text(&path), "plain");
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn deleting_a_cell_removes_it_and_leaves_the_rest_in_place() {
    let f = Fixture::new().await;
    let path = f.main.join("nb.ipynb");
    f.fs.insert(&path, &notebook().to_string());
    let owner = mount(&f).await;

    let invocation = f
        .invoke(call(
            NOTEBOOK_EDIT_TOOL_NAME,
            json!({"notebook_path": path, "cell_id": "second", "mode": "delete"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    let doc: serde_json::Value = serde_json::from_str(&f.fs.text(&path)).unwrap();
    let cells = doc["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0]["id"], json!("first"));
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn notebook_edit_is_not_bounded_by_a_tool_side_directory_check() {
    let f = Fixture::new().await;
    // Directory authorization belongs to the permission module, so a path
    // outside the former grant root is still edited by the tool itself.
    let outside = f.main.join("outside").join("nb.ipynb");
    f.fs.insert(&outside, &notebook().to_string());
    let owner = f
        .context
        .plugin(
            NotebookEditPlugin,
            NotebookEditConfig {
                scope: f.authority.root_scope(),
                registration: f.registration(),
                options: options(&f),
            },
        )
        .await
        .unwrap();

    let invocation = f
        .invoke(call(
            NOTEBOOK_EDIT_TOOL_NAME,
            json!({"notebook_path": outside, "cell_id": "first", "new_source": "x"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&f.fs.text(&outside)).unwrap()["cells"][0]["source"],
        json!("x")
    );
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn workspace_binds_notebook_writes_without_mutating_the_default_root() {
    let f = Fixture::new().await;
    let original = f.main.join("nb.ipynb");
    let selected = f.main.join("worktree");
    let target = selected.join("nb.ipynb");
    let source = notebook().to_string();
    f.fs.insert(&original, &source);
    f.fs.insert(&target, &source);
    let owner = mount(&f).await;
    let mut request = f.call_context().request().clone();
    request.workspace_id = Some(selected.to_str().unwrap().to_owned().into());
    let context = ToolCallContext::new(request, f.policy()).unwrap();
    let input = call(
        NOTEBOOK_EDIT_TOOL_NAME,
        json!({"notebook_path":"nb.ipynb","cell_id":"first","new_source":"worktree"}),
    );
    let ToolPreparation::Ready(prepared) = f.service.prepare(input, context).await.unwrap() else {
        panic!("expected notebook edit");
    };
    let invocation = f.service.invoke(prepared).await.unwrap();
    assert!(!result(&invocation).is_error);
    assert_eq!(f.fs.text(&original), source);
    let edited: serde_json::Value = serde_json::from_str(&f.fs.text(&target)).unwrap();
    assert_eq!(edited["cells"][0]["source"], json!("worktree"));
    owner.dispose().await.unwrap();
    f.close().await;
}
