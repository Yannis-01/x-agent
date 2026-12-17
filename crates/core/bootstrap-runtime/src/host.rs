//! Public host surface consumed by the CLI crate.
//!
//! The CLI is layered above the runtime and must not reach into runtime
//! implementation modules. This facade keeps that dependency on a small,
//! named set of host entry points.

pub use crate::build_info::{FLAG_SETTINGS_PATH, PRODUCT_VERSION, build_commit, installed_version};
pub use crate::device_credentials::token_digest;
pub use crate::mcp_stdio::LocalStdioLauncher;
pub use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
pub use crate::runtime::{release_startup_memory, run, run_launcher};
pub use crate::service::builtin_runtime::BuiltinRuntime;
pub use crate::service::host_activity::drain_timeout;
pub use crate::service::platform_login::{
    PlatformLoginMount, mount_platform_login, resolve_platform_login_policy, take_extension,
    with_extension, with_extension_sync,
};
pub use crate::service::sdk_ready::{ReadyOutput, TerminalReady};
pub use crate::service::{
    FeatureFlagStartup, FeatureFlagStartupFactory, create_data_dir, lock_data_dir,
    migration_recovery_image,
};
pub use core_bootstrap_recovery::{
    committed_or_withdraw, dismiss, handoff_owner, manual_resume, quarantine,
};
