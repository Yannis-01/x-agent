#[path = "support/fixture.rs"]
mod fixture;
use codeagent_plugin_tool_fs::*;
use fixture::*;
use serde_json::json;
use std::sync::{Arc, Mutex, OnceLock, atomic::Ordering};
use tool_execution_contracts::*;

async fn mount_edit(f: &Fixture) -> EditConfig {
    let options = WriteOptions::new(
        f.main.clone(),
        WritePathGrants::new(vec![f.main.clone()], vec![]).unwrap(),
    );
    let rewrite = f.install_rewriter(edit_rewriter(options.clone())).await;
    let kia = f.kia.clone();
    let before_options = options.clone();
    let registration_ref = Arc::new(OnceLock::new());
    let before_ref = registration_ref.clone();
    let before = f
        .install_before(ToolPolicyId::new(), {
            move |owner| {
                let registration_ref = before_ref.clone();
                edit_before(before_options.clone(), kia.clone(), owner, registration_ref)
            }
        })
        .await;
    EditConfig {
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
fn args(f: &Fixture, old: &str, new: &str) -> serde_json::Value {
    json!({"file_path": f.main.join("text.txt"), "old_string": old, "new_string": new})
}

#[tokio::test]
async fn edit_replaces_exact_unique_match() {
    let f = Fixture::new().await;
    f.fs.insert(f.main.join("text.txt"), "alpha beta");
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(EDIT_TOOL_NAME, args(&f, "beta", "gamma")))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{}", out.content);
    let structured = out.structured.as_ref().unwrap();
    assert_eq!(structured["replacements"], 1);
    assert_eq!(structured["committed"], true);
    assert_eq!(f.fs.text(&f.main.join("text.txt")), "alpha gamma");
    f.close().await;
}

#[tokio::test]
async fn edit_declares_its_mutating_subject_to_before_policies() {
    let f = Fixture::new().await;
    f.fs.insert(&f.main.join("text.txt"), "old");
    let seen = Arc::new(Mutex::new(None));
    let slot = seen.clone();
    f.install_before(ToolPolicyId::new(), move |_| {
        let slot = slot.clone();
        Arc::new(move |input: Arc<ToolPolicyInput>| {
            let slot = slot.clone();
            Box::pin(async move {
                *slot.lock().unwrap() = Some((input.registration().effect(), input.subject_path()));
                Ok(PreToolDecision::Allow)
            })
        })
    })
    .await;
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    let invocation = f.invoke(call(EDIT_TOOL_NAME, args(&f, "old", "new"))).await;
    assert!(!result(&invocation).is_error);
    let (effect, subject) = seen.lock().unwrap().take().unwrap();
    assert_eq!(effect, ToolEffect::Mutating);
    assert_eq!(subject.as_deref(), f.main.join("text.txt").to_str());
    f.close().await;
}

#[tokio::test]
async fn edit_refuses_ambiguous_match_without_replace_all() {
    let f = Fixture::new().await;
    f.fs.insert(f.main.join("text.txt"), "x a x a");
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    let invocation = f.invoke(call(EDIT_TOOL_NAME, args(&f, "x", "y"))).await;
    let out = result(&invocation);
    assert!(out.is_error);
    assert!(out.content.contains("more than once"));
    assert_eq!(f.fs.text(&f.main.join("text.txt")), "x a x a");
    f.close().await;
}

#[tokio::test]
async fn edit_replace_all_replaces_every_match() {
    let f = Fixture::new().await;
    f.fs.insert(f.main.join("text.txt"), "x a x a");
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    let mut value = args(&f, "x", "y");
    value["replace_all"] = json!(true);
    let invocation = f.invoke(call(EDIT_TOOL_NAME, value)).await;
    let out = result(&invocation);
    assert!(!out.is_error);
    assert_eq!(out.structured.as_ref().unwrap()["replacements"], 2);
    assert_eq!(f.fs.text(&f.main.join("text.txt")), "y a y a");
    f.close().await;
}

#[tokio::test]
async fn edit_refuses_when_old_string_is_missing() {
    let f = Fixture::new().await;
    f.fs.insert(f.main.join("text.txt"), "alpha");
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(EDIT_TOOL_NAME, args(&f, "missing", "x")))
        .await;
    assert!(result(&invocation).is_error);
    assert_eq!(f.fs.writes.load(Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test]
async fn edit_kia_deny_precedes_fs() {
    let f = Fixture::new().await;
    let path = f.main.join("text.txt");
    f.fs.insert(&path, "alpha");
    f.kia.protect(&path);
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(EDIT_TOOL_NAME, args(&f, "alpha", "beta")))
        .await;
    assert!(denied_by_kia(&invocation));
    assert_eq!(f.fs.writes.load(Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test]
async fn edit_rejects_invalid_shape_before_fs() {
    let f = Fixture::new().await;
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    for value in [
        json!({"file_path": f.main.join("x")}),
        json!({"file_path": f.main.join("x"), "old_string": "", "new_string": "y"}),
        json!({"file_path": f.main.join("x"), "old_string": "a", "new_string": "b", "extra": 1}),
    ] {
        let invocation = f.invoke(call(EDIT_TOOL_NAME, value)).await;
        assert!(
            matches!(
                invocation.outcome(),
                Err(ToolRuntimeError::InvalidInput { .. })
            ),
            "{:?}",
            invocation.outcome()
        );
    }
    assert_eq!(f.fs.writes.load(Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test]
async fn edit_refuses_when_the_version_changes_before_publication() {
    let f = Fixture::new().await;
    f.fs.insert(f.main.join("text.txt"), "alpha beta");
    let _owner = f
        .context
        .plugin(EditPlugin, mount_edit(&f).await)
        .await
        .unwrap();
    f.fs.bump_before_replace();
    let invocation = f
        .invoke(call(EDIT_TOOL_NAME, args(&f, "beta", "gamma")))
        .await;
    let out = result(&invocation);
    assert!(out.is_error, "{:?}", out.content);
    assert_eq!(f.fs.text(&f.main.join("text.txt")), "alpha beta");
    f.close().await;
}
