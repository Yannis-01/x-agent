use super::BuiltinRuntime;
use codeagent_plugin_authorization_and_approval::{FileAccessPolicyConfig, FileAccessPolicyPlugin};
use codeagent_plugin_core_primitives::{
    FileSystemConfig, FileSystemPlugin, FsObservationPolicyConfig, FsObservationPolicyPlugin,
};
use codeagent_plugin_tool_execution::FileSystemClient;
use cordis_rs::{FiberState, Service};
use core_contracts::{
    PluginId,
    config::{FileSystemBackend, Profile},
};
use core_services::base::{FileAccessPolicyService, FileSystemService};
use std::io;

pub(super) async fn mount(
    runtime: &mut BuiltinRuntime,
    profile: &Profile,
) -> io::Result<FileSystemClient> {
    let fs = &profile.core_primitives.fs;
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
            },
        )
        .await?;
    let observation = &fs.observation_policy;
    if observation.enabled {
        let mounted = runtime
            .mount(
                PluginId::from(FsObservationPolicyPlugin::NAME),
                FsObservationPolicyPlugin,
                FsObservationPolicyConfig {
                    max_observed_targets_per_session: observation.max_observed_targets_per_session,
                    max_sessions: observation.max_sessions,
                },
            )
            .await?;
        if mounted != FiberState::Active {
            return Err(io::Error::other(
                "filesystem observation policy did not become active",
            ));
        }
    }
    Ok(FileSystemClient::new(
        runtime.context(),
        observation.enabled,
    ))
}

pub(super) async fn retire(runtime: &mut BuiltinRuntime) -> io::Result<()> {
    for id in [
        FsObservationPolicyPlugin::NAME,
        FileSystemService::NAME,
        FileAccessPolicyService::NAME,
    ] {
        runtime.unmount(&PluginId::from(id)).await?;
    }
    Ok(())
}
