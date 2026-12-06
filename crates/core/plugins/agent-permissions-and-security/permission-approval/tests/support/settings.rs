use codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths;
use configuration_and_feature_flags_contracts::{
    services::{SettingsProvider, SettingsWriter},
    settings::{ConfigRead, SettingsEdit, WorkspaceBinding, WritableSource, WriteFields},
};
use cordis_plugin_sdk::Context;
use std::{fs, path::Path};

pub fn write_user_settings(home: &Path, body: &str) -> SettingsPaths {
    let user_dir = home.join("user");
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(user_dir.join("settings.json"), body).unwrap();
    SettingsPaths {
        home_dir: home.into(),
        user_dir,
        additional_dir: None,
    }
}

pub async fn set_field(
    context: &Context,
    directory: &Path,
    source: WritableSource,
    path: &str,
    value: serde_json::Value,
) {
    let reader = context
        .get::<SettingsProvider>()
        .unwrap()
        .call(|reader, _| reader.clone())
        .unwrap();
    let workspace = reader
        .bind_workspace(WorkspaceBinding {
            root: directory.into(),
            directory: directory.into(),
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .unwrap();
    let ConfigRead::Layer(view) = reader
        .read_config(&workspace, Some(source.into()))
        .await
        .unwrap()
    else {
        panic!("expected a settings layer");
    };
    let change = WriteFields::edits(
        source,
        view.layer.hash.unwrap(),
        vec![SettingsEdit::Set {
            path: path.into(),
            value: value.into(),
        }],
    );
    context
        .get::<SettingsWriter>()
        .unwrap()
        .call_async(move |writer, _| async move { writer.write_fields(&workspace, change).await })
        .await
        .unwrap()
        .unwrap();
}
