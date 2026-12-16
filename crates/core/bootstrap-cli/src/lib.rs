//! Command-line entry points for the Core bootstrap.

mod cli;
pub use cli::platform_login;
pub use cli::{
    BuildMetadata, FeatureFlagStartup, dispatch, main_with_commands,
    main_with_feature_flag_provider, main_with_tui, main_with_tui_build,
};
#[cfg(feature = "acp")]
pub use cli::{AcpStartup, local_acp_kernel, main_with_tui_acp};
