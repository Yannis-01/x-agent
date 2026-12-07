use super::BuiltinRuntime;
use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
use configuration_and_feature_flags_contracts::Profile;
use cordis_rs::Service;
use core_contracts::PluginId;
use fs_contracts::services::FileSystemService;
use std::io;

pub(super) async fn mount(
    runtime: &mut BuiltinRuntime,
    profile: &Profile,
) -> io::Result<FileSystemService> {
    let fs = &profile.fs;
    let cwd = match &fs.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir()?,
    };
    runtime
        .mount_service::<_, FileSystemService>(
            FileSystemPlugin,
            FileSystemConfig {
                cwd,
                max_text_bytes: fs.max_text_bytes,
                diff_basis_max_bytes: fs.diff_basis_max_bytes,
            },
        )
        .await?;
    let service = runtime
        .service::<FileSystemService>()
        .map_err(io::Error::other)?;
    Ok(FileSystemService::clone(&service))
}

pub(super) async fn retire(runtime: &mut BuiltinRuntime) -> io::Result<()> {
    runtime
        .unmount(&PluginId::from(FileSystemService::NAME))
        .await
        .map(|_| ())
}
