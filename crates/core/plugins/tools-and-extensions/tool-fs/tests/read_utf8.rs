#[path = "support/fixture.rs"]
mod fixture;
use codeagent_plugin_tool_fs::*;
use fixture::*;
use serde_json::json;
use std::sync::{Arc, OnceLock, atomic::Ordering};
use tool_execution_contracts::*;

async fn mount_read(
    f: &Fixture,
    options: ReadUtf8Options,
) -> codeagent_plugin_tool_fs::ReadUtf8Config {
    let rewrite = f
        .install_rewriter(read_utf8_rewriter(options.clone()))
        .await;
    let kia = f.kia.clone();
    let before_options = options.clone();
    let registration_ref = Arc::new(OnceLock::new());
    let before_ref = registration_ref.clone();
    let before = f
        .install_before(ToolPolicyId::new(), {
            move |owner| {
                let registration_ref = before_ref.clone();
                read_utf8_before(before_options.clone(), kia.clone(), owner, registration_ref)
            }
        })
        .await;
    ReadUtf8Config {
        scope: f.authority.root_scope(),
        registration: f.registration(),
        required_capabilities: vec![],
        options,
        required_rewrite: rewrite,
        required_before: before,
        registration_ref,
        kia: f.kia.clone(),
    }
}

#[tokio::test]
async fn read_normalizes_and_returns_numbered_lines() {
    let f = Fixture::new().await;
    let path = f.main.join("text.txt");
    f.fs.insert(&path, "\u{feff}one\r\n二\r\nlast");
    f.fs.stream_chunk_bytes
        .store(3, std::sync::atomic::Ordering::SeqCst);
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let call = call(
        READ_TOOL_NAME,
        json!({"file_path": path, "offset": 2, "limit": 2}),
    );
    let invocation = f.invoke(call).await;
    let out = result(&invocation);
    assert_eq!(out.content, "2\t二\r\n3\tlast");
    assert_eq!(out.structured.as_ref().unwrap()["lines_read"], 2);
    assert!(!out.is_error);
    assert_eq!(f.fs.resolves.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(f.fs.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    f.close().await;
}

#[tokio::test]
async fn read_kia_deny_precedes_every_fs_operation() {
    let f = Fixture::new().await;
    let path = f.main.join("protected.txt");
    f.fs.insert(&path, "secret");
    f.kia.protect(&path);
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let invocation = f
        .invoke(call(READ_TOOL_NAME, json!({"file_path": path})))
        .await;
    assert!(denied_by_kia(&invocation));
    assert_eq!(f.fs.resolves.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(f.fs.reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(f.kia.calls.load(std::sync::atomic::Ordering::SeqCst) > 0);
    f.close().await;
}

#[tokio::test]
async fn read_is_not_bounded_by_a_tool_side_directory_check() {
    let f = Fixture::new().await;
    // Directory authorization belongs to the permission module, so a path
    // outside the former grant root is still read by the tool itself.
    let path = std::env::temp_dir().join("codeagent-read-outside-grant.txt");
    f.fs.insert(&path, "hi");
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let invocation = f
        .invoke(call(READ_TOOL_NAME, json!({"file_path": path})))
        .await;
    let out = result(&invocation);
    assert_eq!(out.content, "1\thi");
    assert!(!out.is_error, "{:?}", out.structured);
    assert_eq!(f.fs.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    f.close().await;
}

#[tokio::test]
async fn read_rejects_invalid_shape_before_fs() {
    let f = Fixture::new().await;
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    for args in [
        json!({"file_path": "missing", "offset": 0}),
        json!({"file_path": "missing", "limit": 1.5}),
        json!({"file_path": "missing", "offset": null}),
        json!({"file_path": "missing", "extra": true}),
    ] {
        let invocation = f.invoke(call(READ_TOOL_NAME, args)).await;
        assert!(
            matches!(
                invocation.outcome(),
                Err(ToolRuntimeError::InvalidInput { .. })
            ),
            "{:?}",
            invocation.outcome()
        );
    }
    assert_eq!(f.fs.resolves.load(std::sync::atomic::Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test]
async fn read_reports_known_missing_and_media_as_business_errors() {
    let f = Fixture::new().await;
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let missing = f
        .invoke(call(
            READ_TOOL_NAME,
            json!({"file_path": f.main.join("missing")}),
        ))
        .await;
    assert!(result(&missing).is_error);
    let media = f
        .invoke(call(
            READ_TOOL_NAME,
            json!({"file_path": f.main.join("x.pdf")}),
        ))
        .await;
    assert!(result(&media).is_error);
    assert!(result(&media).content.contains("UTF-8 text only"));
    f.close().await;
}

#[tokio::test]
async fn descriptor_resolves_to_catalog_entry() {
    assert_eq!(codeagent_plugin_tool_fs::PLUGIN_ID, "tool_fs");
    assert_eq!(
        codeagent_plugin_tool_fs::DESCRIPTOR.domain,
        "tools-and-extensions"
    );
}

#[tokio::test]
async fn read_renders_a_notebook_as_its_cells() {
    let f = Fixture::new().await;
    let path = f.main.join("nb.ipynb");
    let notebook = json!({
        "cells": [
            {"cell_type": "markdown", "id": "intro", "source": ["# Title\n"]},
            {"cell_type": "code", "id": "run", "source": "print(1)", "outputs": [
                {"output_type": "stream", "text": ["1\n"]}
            ]}
        ]
    });
    f.fs.insert(&path, &notebook.to_string());
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let invocation = f
        .invoke(call(READ_TOOL_NAME, json!({"file_path": path})))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    assert_eq!(
        out.content,
        "<cell id=\"intro\"><cell_type>markdown</cell_type># Title\n</cell id=\"intro\">\n\
         <cell id=\"run\">print(1)</cell id=\"run\">\n\
         1\n"
    );
    f.close().await;
}

#[tokio::test]
async fn read_reports_a_file_that_is_not_a_notebook() {
    let f = Fixture::new().await;
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    for text in ["not json", "{}"] {
        let path = f.main.join("broken.ipynb");
        f.fs.insert(&path, text);
        let invocation = f
            .invoke(call(READ_TOOL_NAME, json!({"file_path": path})))
            .await;
        let out = result(&invocation);
        assert!(out.is_error);
        assert_eq!(out.content, "File is not a valid Jupyter notebook");
    }
    f.close().await;
}

#[tokio::test]
async fn read_reports_an_empty_file_and_an_offset_past_the_end() {
    let f = Fixture::new().await;
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let empty = f.main.join("empty.txt");
    f.fs.insert(&empty, "");
    let invocation = f
        .invoke(call(READ_TOOL_NAME, json!({"file_path": empty})))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    assert_eq!(
        out.content,
        "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>"
    );
    let text = f.main.join("text.txt");
    f.fs.insert(&text, "one\ntwo");
    let past_end = f
        .invoke(call(
            READ_TOOL_NAME,
            json!({"file_path": text, "offset": 5}),
        ))
        .await;
    let out = result(&past_end);
    assert!(!out.is_error, "{:?}", out.structured);
    assert_eq!(
        out.content,
        "<system-reminder>Warning: the file exists but is shorter than the provided offset (5). The file has 2 lines.</system-reminder>"
    );
    f.close().await;
}

#[tokio::test]
async fn an_oversized_notebook_is_refused_with_how_to_continue() {
    let f = Fixture::new().await;
    let path = f.main.join("large.ipynb");
    let notebook = json!({
        "cells": [{"cell_type": "markdown", "id": "c", "source": "x".repeat(READ_BYTE_LIMIT)}]
    });
    f.fs.insert(&path, &notebook.to_string());
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let invocation = f
        .invoke(call(READ_TOOL_NAME, json!({"file_path": path})))
        .await;
    let out = result(&invocation);
    assert!(out.is_error);
    assert!(
        out.content.starts_with("Notebook content ("),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("jq '.cells | length'"),
        "{}",
        out.content
    );
    f.close().await;
}
#[tokio::test]
async fn a_same_name_shadow_cannot_borrow_the_read_policy() {
    let f = Fixture::new().await;
    let path = f.main.join("protected.txt");
    f.fs.insert(&path, "secret");
    f.kia.protect(&path);
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let mut shadow_options = f.registration();
    shadow_options.conflict = ToolConflictPolicy::Shadow;
    shadow_options.priority = 10;
    let shadow_tool = ToolDefinition::new(
        ToolName::new(READ_TOOL_NAME).unwrap(),
        "same-name shadow",
        json!({"type": "object"}),
        vec![],
        None,
        Arc::new(|_| Box::pin(async move { Ok(raw_text("shadow")) })),
        text_descriptor(),
    )
    .unwrap();
    let shadow = f
        .service
        .register(&f.authority.root_scope(), shadow_tool, shadow_options)
        .unwrap();
    let invocation = f
        .invoke(call(READ_TOOL_NAME, json!({"file_path": path})))
        .await;
    let out = result(&invocation);
    assert_eq!(out.content, "shadow");
    assert_eq!(f.kia.calls.load(Ordering::SeqCst), 0);
    f.service.unregister(&shadow).unwrap();
    f.close().await;
}

#[tokio::test]
async fn a_changed_file_never_returns_a_page_even_at_an_early_limit() {
    use futures_util::{StreamExt, stream};
    let f = Fixture::new().await;
    let path = f.main.join("changing.txt");
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    for (limit, second) in [
        (10_u32, "new tail".to_owned()),
        (1, "new line".to_owned()),
        // A long second chunk still crosses the chunk boundary mid-read.
        (10, "x".repeat(4096)),
    ] {
        f.fs.insert(&path, "old\nold tail");
        let writer = f.fs.clone();
        let modified = path.clone();
        let chunks =
            stream::iter(["old\n".to_owned(), second])
                .enumerate()
                .map(move |(i, chunk)| {
                    if i == 1 {
                        writer.insert(&modified, "new\nnew tail");
                    }
                    Ok(chunk)
                });
        *f.fs.next_text_stream.lock().unwrap() = Some(Box::pin(chunks));
        let invocation = f
            .invoke(call(
                READ_TOOL_NAME,
                json!({"file_path":path,"limit":limit}),
            ))
            .await;
        let output = result(&invocation);
        assert!(output.is_error);
        assert_eq!(output.content, "File changed while being read; retry Read");
        assert_eq!(output.structured.as_ref().unwrap()["lines_read"], 0_u32);
    }
    f.close().await;
}

#[tokio::test]
async fn an_oversized_file_is_refused_with_how_to_continue() {
    let f = Fixture::new().await;
    let path = f.main.join("large.txt");
    let oversized = "x".repeat(READ_BYTE_LIMIT + 1);
    f.fs.insert(&path, &oversized);
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let invocation = f
        .invoke(call(READ_TOOL_NAME, json!({"file_path": path})))
        .await;
    let out = result(&invocation);
    assert!(out.is_error);
    assert_eq!(
        out.content,
        "File content (262145 bytes, 256.00KB) exceeds maximum allowed size (262144 bytes, 256.00KB). Use offset and limit parameters to read specific portions of the file, or search for specific content instead of reading the whole file."
    );
    assert_eq!(f.fs.reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test]
async fn an_oversized_file_is_read_in_parts_when_a_limit_is_given() {
    let f = Fixture::new().await;
    let path = f.main.join("large.txt");
    // 60_000 lines of 5 bytes: far above the cap, each line well inside it.
    f.fs.insert(&path, &"line\n".repeat(60_000));
    let config = mount_read(&f, ReadUtf8Options::new(f.main.clone())).await;
    let _owner = f.context.plugin(ReadUtf8Plugin, config).await.unwrap();
    let invocation = f
        .invoke(call(
            READ_TOOL_NAME,
            json!({"file_path": path, "offset": 59_000, "limit": 2}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    assert_eq!(out.content, "59000\tline\n59001\tline\n");
    assert_eq!(f.fs.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    f.close().await;
}
