use crate::{SdkContract, Version, v1};

/// The v2 route shares its operation metadata and DTOs with v1.
pub const CONFIG_PROVIDERS: SdkContract = SdkContract {
    version: Version::V2,
    operation: v1::config::CONFIG_PROVIDERS.operation,
};
