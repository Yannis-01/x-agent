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
    let grants = ReadPathGrants::new(vec![f.main.clone()], vec![]).unwrap();
    let write_grants = WritePathGrants::new(vec![f.main.clone()], vec![]).unwrap();
    let owner = f
        .context
        .plugin(
            ToolFsPlugin,
            ToolFsConfig {
                scope: f.authority.root_scope(),
                read: f.registration(),
                write: f.registration(),
                edit: f.registration(),
                read_options: ReadUtf8Options::new(f.main.clone(), grants),
                write_options: WriteOptions::new(f.main.clone(), write_grants.clone()),
                edit_options: WriteOptions::new(f.main.clone(), write_grants),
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
