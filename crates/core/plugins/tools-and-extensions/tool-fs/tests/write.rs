#[path = "support/fixture.rs"]
mod fixture;
use codeagent_plugin_tool_fs::*;
use fixture::*;
use serde_json::json;
use std::sync::{Arc, Mutex, OnceLock, atomic::Ordering};
use tool_execution_contracts::*;

async fn mount_write(f: &Fixture, options: WriteOptions) -> WriteConfig {
    let rewrite = f.install_rewriter(write_rewriter(options.clone())).await;
    let kia = f.kia.clone();
    let before_options = options.clone();
    let registration_ref = Arc::new(OnceLock::new());
    let before_ref = registration_ref.clone();
    let before = f
        .install_before(ToolPolicyId::new(), {
            move |owner| {
                let registration_ref = before_ref.clone();
                write_before(before_options.clone(), kia.clone(), owner, registration_ref)
            }
        })
        .await;
    WriteConfig {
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
fn options(f: &Fixture) -> WriteOptions {
    WriteOptions::new(f.main.clone())
}
fn text_of(f: &Fixture, name: &str) -> String {
    f.fs.text(&f.main.join(name))
}

#[tokio::test]
async fn write_freezes_lf_and_creates_one_file() {
    let f = Fixture::new().await;
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": f.main.join("text.txt"), "content": "中\r\nline\rlast"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error && !out.truncated);
    let structured = out.structured.as_ref().unwrap();
    assert_eq!(structured["created"], true);
    assert_eq!(structured["committed"], true);
    assert_eq!(structured["diff"]["after"], "中\nline\nlast");
    assert_eq!(text_of(&f, "text.txt"), "中\nline\nlast");
    assert_eq!(f.fs.writes.load(Ordering::SeqCst), 1);
    f.close().await;
}

#[tokio::test]
async fn write_refuses_existing_target_without_overwrite() {
    let f = Fixture::new().await;
    let path = f.main.join("text.txt");
    f.fs.insert(&path, "original");
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": path, "content": "new"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(out.is_error);
    assert_eq!(out.structured.as_ref().unwrap()["committed"], false);
    assert_eq!(text_of(&f, "text.txt"), "original");
    f.close().await;
}

#[tokio::test]
async fn write_overwrite_replaces_when_version_is_unchanged() {
    let f = Fixture::new().await;
    let path = f.main.join("text.txt");
    f.fs.insert(&path, "original");
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": path, "content": "replacement", "overwrite": true}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.content);
    let structured = out.structured.as_ref().unwrap();
    assert_eq!(structured["committed"], true);
    assert_eq!(structured["created"], false);
    assert!(out.content.starts_with("Updated "));
    assert_eq!(structured["diff"]["before"], "original");
    assert_eq!(structured["diff"]["after"], "replacement");
    assert_eq!(text_of(&f, "text.txt"), "replacement");
    f.close().await;
}

#[tokio::test]
async fn overwrite_reports_an_unavailable_before_image_without_claiming_an_empty_file() {
    let f = Fixture::new().await;
    let path = f.main.join("existing");
    f.fs.insert(&path, "binary\0payload");
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path":path, "content":"new", "overwrite":true}),
        ))
        .await;
    let out = result(&invocation);
    let structured = out.structured.as_ref().unwrap();
    assert!(!out.is_error);
    assert!(out.truncated);
    assert_eq!(structured["committed"], true);
    assert_eq!(structured["diff"]["before"], serde_json::Value::Null);
    assert_eq!(structured["diff"]["after"], "new");
    f.close().await;
}

#[tokio::test]
async fn write_declares_its_mutating_subject_to_before_policies() {
    let f = Fixture::new().await;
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
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": "text.txt", "content": "body"}),
        ))
        .await;
    assert!(!result(&invocation).is_error);
    let (effect, subject) = seen.lock().unwrap().take().unwrap();
    assert_eq!(effect, ToolEffect::Mutating);
    assert_eq!(subject.as_deref(), f.main.join("text.txt").to_str());
    f.close().await;
}

#[tokio::test]
async fn write_kia_deny_precedes_fs_and_reports_policy_denial() {
    let f = Fixture::new().await;
    let path = f.main.join("protected.txt");
    f.fs.insert(&path, "secret");
    f.kia.protect(&path);
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": path, "content": "x", "overwrite": true}),
        ))
        .await;
    assert!(denied_by_kia(&invocation));
    assert_eq!(f.fs.writes.load(Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test]
async fn write_is_not_bounded_by_a_tool_side_directory_check() {
    let f = Fixture::new().await;
    // Directory authorization belongs to the permission module, so a path
    // outside the former grant root is still written by the tool itself.
    let path = std::env::temp_dir().join("codeagent-write-outside-grant.txt");
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": path, "content": "x"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    assert_eq!(f.fs.text(&path), "x");
    assert_eq!(f.fs.writes.load(Ordering::SeqCst), 1);
    f.close().await;
}

#[tokio::test]
async fn write_rejects_invalid_shape_before_fs() {
    let f = Fixture::new().await;
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    for args in [
        json!({"file_path": "missing"}),
        json!({"file_path": "missing", "content": 1}),
        json!({"file_path": "", "content": "x"}),
        json!({"file_path": "missing", "content": "x", "extra": true}),
    ] {
        let invocation = f.invoke(call(WRITE_TOOL_NAME, args)).await;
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
async fn overwrite_refuses_when_the_version_changes_before_publication() {
    let f = Fixture::new().await;
    let path = f.main.join("stale.txt");
    f.fs.insert(&path, "original");
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    f.fs.bump_before_replace();
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": path, "content": "replacement", "overwrite": true}),
        ))
        .await;
    let out = result(&invocation);
    assert!(out.is_error, "{:?}", out.content);
    assert_eq!(text_of(&f, "stale.txt"), "original");
    f.close().await;
}
#[tokio::test]
async fn a_same_name_shadow_cannot_borrow_the_write_policy() {
    let f = Fixture::new().await;
    let path = f.main.join("protected.txt");
    f.fs.insert(&path, "secret");
    f.kia.protect(&path);
    let _owner = f
        .context
        .plugin(WritePlugin, mount_write(&f, options(&f)).await)
        .await
        .unwrap();
    let mut shadow_options = f.registration();
    shadow_options.conflict = ToolConflictPolicy::Shadow;
    shadow_options.priority = 10;
    let shadow_tool = ToolDefinition::new(
        ToolName::new(WRITE_TOOL_NAME).unwrap(),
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
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": path, "content": "x", "overwrite": true}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.content);
    assert_eq!(f.kia.calls.load(Ordering::SeqCst), 0);
    f.service.unregister(&shadow).unwrap();
    f.close().await;
}
