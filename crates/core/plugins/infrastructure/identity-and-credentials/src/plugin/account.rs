//! The trusted host supplies signed-in account changes. Consumers get a read-only watch.

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_services::base::{AccountIdentity, AccountIdentityService};
use std::{convert::Infallible, sync::Arc};
use tokio::sync::watch;

pub struct AccountIdentityPlugin;

impl AccountIdentityPlugin {
    /// Read the initial account supplied by the trusted launcher and its user cache.
    pub fn inherited_identity() -> AccountIdentity {
        crate::enterprise::inherited_identity()
    }
}

pub struct AccountIdentityPublisher {
    account: watch::Sender<AccountIdentity>,
    cancellation: GenerationCancellation,
}

impl AccountIdentityPublisher {
    pub fn publish(&self, account: AccountIdentity) -> bool {
        self.account.send_if_modified(|current| {
            if self.cancellation.is_cancelled() || *current == account {
                return false;
            }
            *current = account;
            true
        })
    }
}

impl Service for AccountIdentityPublisher {
    const NAME: &'static str = "codeagent.account-identity-publisher";
}

impl Plugin for AccountIdentityPlugin {
    type Config = AccountIdentity;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        AccountIdentityPublisher::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        identity: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let (account, view) = watch::channel(identity.clone());
        let cleanup = account.clone();
        ctx.defer_sync("clear account identity", move || {
            cleanup.send_replace(AccountIdentity::default());
            Ok::<_, Infallible>(())
        })?;
        ctx.provide(Arc::new(AccountIdentityService::new(view)))?;
        ctx.provide(Arc::new(AccountIdentityPublisher {
            account,
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
