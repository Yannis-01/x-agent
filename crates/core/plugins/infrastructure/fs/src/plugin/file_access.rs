use cordis_plugin_sdk::{GenerationCancellation, Plugin, PluginRunContext, ResourceError, Service};
use core_contracts::{
    CallContext, WorkspaceId,
    fs::{FileAccessPolicy, FsAccessMode, FsError, FsErrorCode},
};
use core_services::base::{FileAccessPolicyBackend, FileAccessPolicyService};
use std::{collections::BTreeMap, fs, io, path::Path, sync::Arc};

#[derive(Clone, Debug, Default)]
pub struct FileAccessPolicyConfig {
    pub default: FileAccessPolicy,
    pub workspaces: BTreeMap<WorkspaceId, FileAccessPolicy>,
}

pub struct FileAccessPolicyPlugin;

impl Plugin for FileAccessPolicyPlugin {
    type Config = FileAccessPolicyConfig;
    type Input = FileAccessPolicyConfig;
    type PrepareError = io::Error;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        FileAccessPolicyService::NAME
    }

    fn prepare(&self, mut config: Self::Config) -> Result<Self::Input, io::Error> {
        for policy in std::iter::once(&mut config.default).chain(config.workspaces.values_mut()) {
            for root in &mut policy.writable_roots {
                require_absolute(root)?;
                let canonical = fs::canonicalize(&*root)?;
                if !canonical.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "a writable root must be a directory",
                    ));
                }
                *root = canonical;
            }
            for root in &policy.denied_write_roots {
                require_absolute(root)?;
            }
        }
        Ok(config)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(FileAccessPolicyService::new(ScopedFilePolicy {
            config: config.clone(),
            generation: ctx.cancellation(),
        })))?;
        Ok(())
    }
}

fn require_absolute(path: &Path) -> io::Result<()> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file policy roots must be absolute",
        ))
    }
}

struct ScopedFilePolicy {
    config: FileAccessPolicyConfig,
    generation: GenerationCancellation,
}

impl FileAccessPolicyBackend for ScopedFilePolicy {
    fn resolve(&self, context: Option<&CallContext>) -> Result<FileAccessPolicy, FsError> {
        if self.generation.is_cancelled() {
            return Err(FsError::new(
                FsErrorCode::Unavailable,
                "file access policy is retired",
            ));
        }
        let Some(context) = context else {
            return Ok(self.config.default.clone());
        };
        if context.subject_id.is_empty()
            || context.session_id.as_ref().is_none_or(|id| id.is_empty())
        {
            return Ok(FileAccessPolicy::default());
        }
        let policy = context
            .workspace_id
            .as_ref()
            .and_then(|id| self.config.workspaces.get(id))
            .unwrap_or(&self.config.default);
        Ok(policy.clone())
    }

    fn default_mode(&self) -> FsAccessMode {
        self.config.default.mode
    }
}
