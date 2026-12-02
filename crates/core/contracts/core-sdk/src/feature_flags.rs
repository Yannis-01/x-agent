//! Process-local feature flags for the interactive and headless clients.

pub use codeagent_feature_flag_runtime::ClientType;
use codeagent_feature_flag_runtime::{
    FeatureFlags, ProcessOptions, SESSION_ID, config_from_process,
};
use core_contracts::{
    SessionId,
    feature_flags::{FeatureAttributes, FeatureEvaluation},
    identity::AccountIdentity,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};

static PROCESS: Mutex<Weak<ProcessRuntime>> = Mutex::new(Weak::new());

/// A handle to the client process's feature flags, outside its connection and reconnect tasks.
pub struct ClientFeatureFlags(Arc<ProcessRuntime>);

struct ProcessRuntime {
    flags: FeatureFlags,
    account: watch::Sender<AccountIdentity>,
    refresh: Option<JoinHandle<()>>,
}

impl ClientFeatureFlags {
    /// Reuse the active instance or warm the cache and schedule its refresh on this Tokio runtime.
    pub fn start(client_type: ClientType, cli_version: &str) -> Self {
        let executor = Handle::current();
        let mut process = PROCESS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(runtime) = process.upgrade() {
            return Self(runtime);
        }
        let config = config_from_process(ProcessOptions {
            client_type,
            cli_version: Some(cli_version.into()),
            ..ProcessOptions::default()
        });
        let (account, identity) =
            watch::channel(agent_local_credentials::inherited_account_identity());
        let (flags, refresh) = FeatureFlags::prepare(&config, Some(identity));
        let runtime = Arc::new(ProcessRuntime {
            flags,
            account,
            refresh: refresh.map(|refresh| executor.spawn(refresh)),
        });
        *process = Arc::downgrade(&runtime);
        Self(runtime)
    }

    /// Called by a trusted host after enterprise sign-in, token refresh, or sign-out.
    pub fn publish_account_identity(&self, account: AccountIdentity) -> bool {
        self.0.account.send_if_modified(|current| {
            if *current == account {
                return false;
            }
            *current = account;
            true
        })
    }

    pub fn set_session(&self, session: &SessionId) {
        self.0
            .flags
            .set_attribute(SESSION_ID, Value::from(session.as_str()));
    }

    pub fn eval_feature(&self, key: &str) -> FeatureEvaluation {
        self.0
            .flags
            .evaluate(key, &FeatureAttributes::new(), || None)
    }

    pub fn is_on(&self, key: &str) -> bool {
        self.eval_feature(key).is_on()
    }

    pub fn get_feature_value<T: DeserializeOwned>(&self, key: &str, default: T) -> T {
        self.eval_feature(key).into_value_or(default)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.flags.subscribe()
    }

    /// Release this handle. The last handle stops and joins the refresh task.
    pub async fn shutdown(self) {
        if let Some(mut runtime) = Arc::into_inner(self.0)
            && let Some(refresh) = runtime.refresh.take()
        {
            refresh.abort();
            // An aborted task resolves to a join error, which is the expected outcome here.
            let _ = refresh.await;
        }
    }
}

impl Drop for ProcessRuntime {
    fn drop(&mut self) {
        if let Some(refresh) = &self.refresh {
            refresh.abort();
        }
    }
}
