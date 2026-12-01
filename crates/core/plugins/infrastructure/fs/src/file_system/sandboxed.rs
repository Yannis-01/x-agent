use super::path::resolve;
use core_contracts::{
    CallContext,
    fs::{FsAccessMode, FsError, FsErrorCode, FsTarget},
};
use core_services::base::FileAccessPolicyService;
use std::{fs, path::Path, sync::Arc};

/// Adds the shared policy's mutation fence to the local provider.
#[derive(Clone)]
pub(crate) struct SandboxedBackend(pub Arc<FileAccessPolicyService>);

impl SandboxedBackend {
    pub(crate) fn check(
        &self,
        target: &FsTarget,
        context: Option<&CallContext>,
    ) -> Result<(), FsError> {
        let policy = self.0.resolve(context)?;
        let denied = || {
            FsError::access_denied(
                policy.mode,
                format!("file access denied under {} mode", policy.mode.as_str()),
            )
        };
        if policy.mode == FsAccessMode::ReadOnly {
            return Err(denied());
        }
        let fresh = resolve(target.display_path(), Path::new(""))?;
        if fresh.key() != target.key() {
            return Err(FsError::new(
                FsErrorCode::StaleVersion,
                "file path has changed, resolve it again",
            ));
        }
        let physical = fresh.key().as_path();
        for root in policy.denied_write_roots {
            let root = resolve(&root, Path::new(""))?;
            if physical.starts_with(root.key().as_path()) {
                return Err(denied());
            }
        }
        if policy.mode == FsAccessMode::WorkspaceWrite
            && !policy.writable_roots.iter().any(|root| {
                // A trusted grant is pinned to a physical root when the policy is prepared.
                // If that root goes away or is redirected, the grant becomes unusable.
                physical.starts_with(root)
                    && fs::canonicalize(root).is_ok_and(|canonical| &canonical == root)
                    && root.is_dir()
            })
        {
            return Err(denied());
        }
        Ok(())
    }
}
