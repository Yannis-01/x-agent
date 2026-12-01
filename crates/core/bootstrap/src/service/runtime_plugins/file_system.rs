use super::BuiltinRuntime;
use codeagent_plugin_fs::{
    FileAccessPolicyConfig, FileAccessPolicyPlugin, FileSystemConfig, FileSystemPlugin,
    ReadStateConfig,
};
use cordis_rs::Service;
use core_contracts::{
    PluginId,
    config::{FileSystemBackend, Profile},
};
use core_services::base::{FileAccessPolicyService, FileSystemService};
use std::io;

pub(super) async fn mount(
    runtime: &mut BuiltinRuntime,
    profile: &Profile,
) -> io::Result<FileSystemService> {
    let fs = &profile.fs;
    let sandboxed = fs.backend == FileSystemBackend::Sandboxed;
    if sandboxed {
        let access = &profile.security.file_access;
        runtime
            .mount_service::<_, FileAccessPolicyService>(
                FileAccessPolicyPlugin,
                FileAccessPolicyConfig {
                    default: access.default.clone(),
                    workspaces: access
                        .workspaces
                        .iter()
                        .map(|(id, policy)| (id.clone().into(), policy.clone()))
                        .collect(),
                },
            )
            .await?;
    }
    let cwd = match &fs.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir()?,
    };
    runtime
        .mount_service::<_, FileSystemService>(
            FileSystemPlugin,
            FileSystemConfig {
                cwd,
                sandboxed,
                max_text_bytes: fs.max_text_bytes,
                diff_basis_max_bytes: fs.diff_basis_max_bytes,
                max_dir_entries: fs.max_dir_entries,
                read_state: ReadStateConfig {
                    max_entries: fs.read_state.max_entries,
                    max_bytes: fs.read_state.max_bytes,
                },
            },
        )
        .await?;
    let service = runtime
        .service::<FileSystemService>()
        .map_err(io::Error::other)?;
    Ok(FileSystemService::clone(&service))
}

pub(super) async fn retire(runtime: &mut BuiltinRuntime) -> io::Result<()> {
    for id in [FileSystemService::NAME, FileAccessPolicyService::NAME] {
        runtime.unmount(&PluginId::from(id)).await?;
    }
    Ok(())
}
