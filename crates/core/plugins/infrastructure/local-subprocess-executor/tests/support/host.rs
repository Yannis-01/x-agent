use codeagent_plugin_local_subprocess_executor::{LocalSubprocessHost, LocalSubprocessHostConfig};
use std::{num::NonZeroUsize, time::Duration};

pub fn host(capacity: usize) -> LocalSubprocessHost {
    codeagent_environment_host::ensure_test_host();
    LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: NonZeroUsize::new(capacity).unwrap(),
        retirement_observation_timeout: Duration::from_secs(2),
        post_kill_confirmation_timeout: Duration::from_secs(1),
    })
    .unwrap()
}
