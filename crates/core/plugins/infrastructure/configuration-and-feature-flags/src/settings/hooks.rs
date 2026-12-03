use super::{Input, SettingsEngine};
use configuration_and_feature_flags_contracts::settings::{ConfigRead, SettingsError};
use std::path::Path;

impl SettingsEngine {
    /// The configured policy is taken from the last accepted configuration, never from the candidate.
    pub(crate) async fn expects_change_hook(&self, path: &Path) -> Result<bool, SettingsError> {
        let handles: Vec<_> = self
            .state()
            .workspaces
            .iter()
            .filter(|(_, entry)| {
                entry
                    .workspace
                    .layers
                    .iter()
                    .any(|(_, i)| matches!(i,Input::File(f) if f.target.path()==path))
            })
            .map(|(handle, _)| handle.clone())
            .collect();
        for handle in handles {
            let view = match self.read_config(&handle, None).await {
                Ok(ConfigRead::Workspace(view)) => view,
                Err(SettingsError::UnknownWorkspace) => continue,
                Err(e) => return Err(e),
                _ => continue,
            };
            if view
                .effective
                .get("disableAllHooks")
                .and_then(|v| v.as_bool())
                == Some(true)
            {
                continue;
            }
            if view
                .effective
                .get("hooks")
                .and_then(|h| h.get("ConfigChange"))
                .and_then(|v| v.as_array())
                .is_some_and(|rules| !rules.is_empty())
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
