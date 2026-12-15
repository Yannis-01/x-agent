#[path = "support/directory.rs"]
#[allow(dead_code)]
mod directory;
#[path = "support/grep_engine.rs"]
mod grep_support;
#[path = "support/runtime.rs"]
mod runtime_support;
#[path = "support/grep_tool.rs"]
mod support;

use serde_json::json;
use std::sync::Arc;
use support::*;
use tool_execution_contracts::*;

#[tokio::test]
async fn five_field_schema_owned_rewrite_and_real_three_mode_results_share_one_frozen_call() {
    let f = Fixture::new().await;
    f.backend.file("main/note.txt", "hit hit\nquiet\nhit\n");
    let info = f
        .runtime
        .lookup(&runtime_support::name("Grep"), &f.policy())
        .unwrap()
        .unwrap();
    assert_eq!(
        info.schema.input_schema["properties"]
            .as_object()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(
        info.schema.input_schema["required"],
        json!(["pattern", "path", "mode"])
    );
    assert_eq!(info.schema.input_schema["additionalProperties"], false);
    assert_eq!(f.backend.native.snapshot().released_total, 0);
    for mode in ["content", "count", "files_with_matches"] {
        let original = json!({"pattern":"hit","path":"sub/../note.txt","mode":mode});
        let ToolPreparation::Ready(prepared) = f.prepare(original.clone()).await else {
            panic!("valid call was not ready")
        };
        assert_eq!(prepared.data().call().arguments, original);
        let effective = prepared.data().effective_arguments();
        assert_eq!(effective["path"], json!(f.backend.main.join("note.txt")));
        assert_eq!(
            (
                effective["head_limit"].as_u64(),
                effective["offset"].as_u64()
            ),
            (Some(250), Some(0))
        );
        assert!(prepared.data().rewrite_report().applied() >= 1);
        assert_eq!(
            f.runtime.execution_mode(&prepared).unwrap(),
            ToolExecutionMode::Parallel
        );
        let (first, second) = tokio::join!(
            f.runtime.invoke(prepared.clone()),
            f.runtime.invoke(prepared)
        );
        let first = first.unwrap();
        assert!(Arc::ptr_eq(&first, &second.unwrap()));
        let value = result(&first);
        assert!(!value.is_error);
        assert!(!value.truncated);
        let structured = value.structured.as_ref().unwrap();
        assert_eq!(structured["mode"], mode);
        match mode {
            "content" => {
                assert_eq!(structured["lines"].as_array().unwrap().len(), 2);
                assert_eq!(structured["lines"][0]["path"], "note.txt");
                assert!(value.content.contains("\"note.txt\":1:"));
            }
            "count" => {
                assert_eq!(structured["total_matches"], 2);
                assert_eq!(structured["matched_files"], 1);
            }
            _ => assert_eq!(structured["paths"], json!(["note.txt"])),
        }
    }
    f.idle().await;
    assert_eq!(f.backend.native.snapshot().released_total, 3);
    f.close().await;
}

#[tokio::test]
async fn unknown_ts_fields_missing_required_fields_and_invalid_pagination_never_execute() {
    let f = Fixture::new().await;
    f.backend.file("main/a.txt", "hit\n");
    let base = json!({"pattern":"hit","path":"a.txt","mode":"content"});
    let mut cases = Vec::new();
    for field in ["pattern", "path", "mode"] {
        let mut value = base.clone();
        value.as_object_mut().unwrap().remove(field);
        cases.push(value);
    }
    for field in [
        "output_mode",
        "glob",
        "type",
        "-i",
        "-n",
        "-A",
        "-B",
        "-C",
        "context",
        "multiline",
        "owner",
    ] {
        let mut value = base.clone();
        value[field] = json!(false);
        cases.push(value);
    }
    for field in ["head_limit", "offset"] {
        for invalid in [
            json!(-1),
            json!(1.5),
            json!(u64::from(u32::MAX) + 1),
            json!("1"),
            json!(null),
            json!(true),
        ] {
            let mut value = base.clone();
            value[field] = invalid;
            cases.push(value);
        }
    }
    for value in cases {
        let invocation = f.invoke(value).await;
        assert!(matches!(
            invocation.outcome(),
            Err(ToolRuntimeError::InvalidInput { .. })
        ));
        assert_eq!(invocation.execution(), ToolExecutionState::NotStarted);
    }
    f.idle().await;
    assert_eq!(f.backend.native.snapshot().released_total, 0);
    assert_eq!(
        f.backend
            .kia
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    f.close().await;
}

#[tokio::test]
async fn missing_root_is_an_explicit_completed_business_error_and_empty_results_are_successful() {
    let f = Fixture::new().await;
    f.backend.file("main/a.txt", "quiet\n");
    let missing = f
        .invoke(json!({"pattern":"hit","path":"missing.txt","mode":"files_with_matches"}))
        .await;
    assert_eq!(missing.execution(), ToolExecutionState::Returned);
    assert!(result(&missing).is_error);
    assert_eq!(
        result(&missing).structured.as_ref().unwrap()["code"],
        "invalid_input"
    );
    assert_eq!(f.backend.native.snapshot().released_total, 0);
    for head in [json!(1.0), json!(u32::MAX)] {
        let ToolPreparation::Ready(prepared) = f.prepare(json!({"pattern":"hit","path":"a.txt","mode":"content","head_limit":head,"offset":0.0})).await else { panic!("valid integer pagination was rejected") };
        assert!(prepared.data().effective_arguments()["head_limit"].is_u64());
        assert!(prepared.data().effective_arguments()["offset"].is_u64());
        let empty = f.runtime.invoke(prepared).await.unwrap();
        assert!(!result(&empty).is_error);
        assert_eq!(result(&empty).content, "No matches found");
    }
    f.close().await;
}

#[tokio::test]
async fn real_kia_filtering_happens_before_the_descriptor_and_statistics_do_not_reappear() {
    let f = Fixture::new().await;
    let secret = f.backend.file("external/secret.txt", "hit SECRET\nhit\n");
    f.backend.file("external/public.txt", "hit PUBLIC\n");
    f.backend.protect(&secret);
    for mode in ["content", "count", "files_with_matches"] {
        let invocation = f
            .invoke(json!({"pattern":"hit","path":"../external","mode":mode,"head_limit":0}))
            .await;
        let value = result(&invocation);
        assert!(!value.is_error);
        assert!(!value.content.contains("secret"));
        assert!(!value.content.contains("SECRET"));
        let structured = value.structured.as_ref().unwrap();
        assert!(!structured.to_string().contains("secret"));
        if mode == "count" {
            assert_eq!(structured["total_matches"], 1);
            assert_eq!(structured["matched_files"], 1);
        }
    }
    f.close().await;
}

#[tokio::test]
async fn real_default_limit_zero_and_offset_are_materialized_without_engine_side_paging() {
    let f = Fixture::new().await;
    f.backend.file("main/many.txt", &"hit\n".repeat(300));
    let default = f
        .invoke(json!({"pattern":"hit","path":"many.txt","mode":"content"}))
        .await;
    assert_eq!(
        result(&default).structured.as_ref().unwrap()["lines"]
            .as_array()
            .unwrap()
            .len(),
        250
    );
    assert!(result(&default).truncated);
    let unlimited = f
        .invoke(json!({"pattern":"hit","path":"many.txt","mode":"content","head_limit":0}))
        .await;
    assert_eq!(
        result(&unlimited).structured.as_ref().unwrap()["lines"]
            .as_array()
            .unwrap()
            .len(),
        300
    );
    assert!(!result(&unlimited).truncated);
    let page = f
        .invoke(
            json!({"pattern":"hit","path":"many.txt","mode":"content","head_limit":2,"offset":250}),
        )
        .await;
    let structured = result(&page).structured.as_ref().unwrap();
    assert_eq!(structured["lines"][0]["line_number"], 251);
    assert_eq!(structured["lines"][1]["line_number"], 252);
    assert!(result(&page).truncated);
    f.close().await;
}

#[tokio::test]
async fn actual_unicode_special_names_and_long_previews_remain_unambiguous_and_explicitly_truncated()
 {
    let f = Fixture::new().await;
    let name = if cfg!(unix) {
        "quote' 用户\nback\\slash.txt"
    } else {
        "quote' 用户.txt"
    };
    f.backend.file(
        &format!("main/{name}"),
        &format!("hit{}\n", "用户".repeat(300)),
    );
    let invocation = f
        .invoke(json!({"pattern":"hit","path":name,"mode":"content"}))
        .await;
    let value = result(&invocation);
    let structured = value.structured.as_ref().unwrap();
    assert_eq!(structured["lines"][0]["path"], name);
    assert!(structured["lines"][0]["text"].as_str().unwrap().len() <= 500);
    assert_eq!(structured["lines"][0]["truncated"], true);
    assert!(value.truncated);
    assert!(
        value
            .content
            .contains(&serde_json::to_string(name).unwrap())
    );
    assert!(value.content.contains("line truncated"));
    assert!(!value.is_error);
    f.close().await;
}

#[tokio::test]
async fn workspace_controls_grep_query_and_relative_results() {
    let f = Fixture::new().await;
    f.backend.file("main/note.txt", "miss");
    let path = f.backend.file("other/note.txt", "hit");
    let mut request = f.context().request().clone();
    request.workspace_id = Some(path.parent().unwrap().to_str().unwrap().to_owned().into());
    let context = ToolCallContext::new(request, f.policy()).unwrap();
    let call = runtime_support::call(
        "Grep",
        json!({"pattern":"hit","path":"note.txt","mode":"files_with_matches"}),
    );
    let ToolPreparation::Ready(prepared) = f.runtime.prepare(call, context).await.unwrap() else {
        panic!("expected workspace search");
    };
    let resolved = prepared.data().effective_arguments()["path"]
        .as_str()
        .unwrap();
    assert_eq!(std::path::Path::new(resolved), path);
    let invoked = f.runtime.invoke(prepared).await.unwrap();
    assert_eq!(
        result(&invoked).structured.as_ref().unwrap()["paths"],
        json!(["note.txt"])
    );
    f.close().await;
}
