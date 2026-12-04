//! Generation-scoped binding of the trusted host's login handles.

use cordis_plugin_sdk::{GenerationCancellation, PluginRunContext};
use identity_and_credentials_contracts::platform_login::LoginError;
use std::{
    io,
    sync::{Arc, Mutex},
};

#[cfg(test)]
#[path = "../../tests/unit/plugin/tests/platform_login_binding.rs"]
mod tests;

pub(super) struct PlatformLoginBinding<T>(Mutex<Option<(GenerationCancellation, Arc<T>)>>);

impl<T> Default for PlatformLoginBinding<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T: Send + Sync + 'static> PlatformLoginBinding<T> {
    pub(super) fn current(&self) -> Result<Arc<T>, LoginError> {
        self.0
            .lock()
            .map_err(|_| LoginError::ProviderUnavailable)?
            .as_ref()
            .filter(|(generation, _)| !generation.is_cancelled())
            .map(|(_, value)| value.clone())
            .ok_or(LoginError::ProviderUnavailable)
    }

    pub(super) fn bind(
        self: &Arc<Self>,
        ctx: &PluginRunContext,
        label: &'static str,
        value: T,
    ) -> Result<(), LoginError> {
        let mut current = self.0.lock().map_err(|_| LoginError::ProviderUnavailable)?;
        if current
            .as_ref()
            .is_some_and(|(generation, _)| !generation.is_cancelled())
        {
            return Err(LoginError::ProviderUnavailable);
        }
        let value = Arc::new(value);
        let retired = value.clone();
        let slot = Arc::downgrade(self);
        ctx.defer_sync(label, move || {
            if let Some(slot) = slot.upgrade() {
                let mut current = slot
                    .0
                    .lock()
                    .map_err(|_| io::Error::other("platform login binding lock is poisoned"))?;
                // Compare the exact binding so delayed cleanup cannot erase a successor.
                if current
                    .as_ref()
                    .is_some_and(|(_, value)| Arc::ptr_eq(value, &retired))
                {
                    *current = None;
                }
            }
            Ok::<_, io::Error>(())
        })
        .map_err(|_| LoginError::ProviderUnavailable)?;
        *current = Some((ctx.cancellation(), value));
        Ok(())
    }
}
