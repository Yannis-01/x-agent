//! The suite plugin registers every file tool from one Cordis generation and
//! owns the rewriters and before policies each definition requires.
#[path = "support/fixture.rs"]
mod fixture;
use codeagent_plugin_tool_fs::*;
use fixture::*;
use tool_execution_contracts::{ToolCatalog, ToolEffect, ToolName};

#[tokio::test]
async fn suite_registers_every_file_tool_and_withdraws_them_together() {
    let f = Fixture::new().await;
    let owner = f
        .context
        .plugin(
            ToolFsPlugin,
            ToolFsConfig {
                scope: f.authority.root_scope(),
                read: f.registration(),
                write: f.registration(),
                edit: f.registration(),
                read_options: ReadUtf8Options::new(f.main.clone()),
                write_options: WriteOptions::new(f.main.clone()),
                edit_options: WriteOptions::new(f.main.clone()),
                kia: f.kia.clone(),
            },
        )
        .await
        .unwrap();
    let access = f.policy();
    for name in [READ_TOOL_NAME, WRITE_TOOL_NAME, EDIT_TOOL_NAME] {
        let found = f
            .service
            .lookup(&ToolName::new(name).unwrap(), &access)
            .unwrap_or_else(|error| panic!("lookup {name}: {error}"));
        assert!(found.is_some(), "{name} was not registered");
        let effect = found.unwrap().effect;
        let expected = if name == READ_TOOL_NAME {
            ToolEffect::ReadOnly
        } else {
            ToolEffect::Mutating
        };
        assert_eq!(effect, expected, "{name} declared the wrong effect");
    }

    owner.dispose().await.unwrap();
    for name in [READ_TOOL_NAME, WRITE_TOOL_NAME, EDIT_TOOL_NAME] {
        let found = f
            .service
            .lookup(&ToolName::new(name).unwrap(), &access)
            .unwrap_or_else(|error| panic!("lookup {name}: {error}"));
        assert!(found.is_none(), "{name} outlived its suite");
    }
}

#[tokio::test]
async fn per_call_workspaces_freeze_relative_paths_and_preserve_version_checks() {
    use serde_json::json;
    let f = Fixture::new().await;
    let owner = f
        .context
        .plugin(
            ToolFsPlugin,
            ToolFsConfig {
                scope: f.authority.root_scope(),
                read: f.registration(),
                write: f.registration(),
                edit: f.registration(),
                read_options: ReadUtf8Options::new(f.main.clone()),
                write_options: WriteOptions::new(f.main.clone()),
                edit_options: WriteOptions::new(f.main.clone()),
                kia: f.kia.clone(),
            },
        )
        .await
        .unwrap();
    let a = f.main.join("a");
    let b = f.main.join("b");
    let name = "shared.txt";
    f.fs.insert(f.main.join(name), "host");
    let write = |text: &str| call(WRITE_TOOL_NAME, json!({"file_path":name,"content":text}));
    let (one, two) = tokio::join!(
        f.invoke_in("a", &a, write("alpha")),
        f.invoke_in("b", &b, write("beta")),
    );
    assert!(!result(&one).is_error && !result(&two).is_error);
    let edit = |old: &str| {
        call(
            EDIT_TOOL_NAME,
            json!({"file_path":name,"old_string":old,"new_string":"edited"}),
        )
    };
    let edited = f.invoke_in("a", &a, edit("alpha")).await;
    assert!(!result(&edited).is_error);
    let read = || call(READ_TOOL_NAME, json!({"file_path":name}));
    let (one, two) = tokio::join!(f.invoke_in("a", &a, read()), f.invoke_in("b", &b, read()),);
    assert_eq!(result(&one).content, "1\tedited");
    assert_eq!(result(&two).content, "1\tbeta");
    f.fs.bump_before_replace();
    let stale = f.invoke_in("b", &b, edit("beta")).await;
    assert!(result(&stale).is_error);
    assert_eq!(f.fs.text(&b.join(name)), "beta");
    assert_eq!(f.fs.text(&f.main.join(name)), "host");
    assert!(
        f.kia
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|(cwd, path)| { (cwd == &a || cwd == &b) && path == &cwd.join(name) })
    );
    // A different session publishes new bytes while the selected text still exists.
    let overwrite = |text: &str| {
        call(
            WRITE_TOOL_NAME,
            json!({"file_path":"./shared.txt","content":text,"overwrite":true}),
        )
    };
    assert!(!result(f.invoke_in("b", &b, read()).await.as_ref()).is_error);
    // Overwrite requires a prior Read in the overwriting session, so "other" reads first.
    assert!(!result(f.invoke_in("other", &b, read()).await.as_ref()).is_error);
    let other = f.invoke_in("other", &b, overwrite("beta\nelsewhere")).await;
    assert!(!result(&other).is_error);
    for operation in [edit("beta"), overwrite("lost")] {
        let stale = f.invoke_in("b", &b, operation).await;
        assert!(result(&stale).is_error && result(&stale).content.contains("re-read"));
        assert_eq!(f.fs.text(&b.join(name)), "beta\nelsewhere");
    }
    assert!(!result(f.invoke_in("b", &b, read()).await.as_ref()).is_error);
    assert!(!result(f.invoke_in("b", &b, edit("beta")).await.as_ref()).is_error);
    assert_eq!(f.fs.text(&b.join(name)), "edited\nelsewhere");
    // A successful local write advances the session's expected version.
    assert!(!result(f.invoke_in("b", &b, overwrite("stable")).await.as_ref()).is_error);
    f.fs.rewrite_preserving_version(&b.join(name), "mutate");
    assert!(result(f.invoke_in("b", &b, overwrite("lost")).await.as_ref()).is_error);
    assert_eq!(f.fs.text(&b.join(name)), "mutate");
    let fallback = f.invoke(read()).await;
    assert_eq!(result(&fallback).content, "1\thost");
    owner.dispose().await.unwrap();
    f.close().await;
}
