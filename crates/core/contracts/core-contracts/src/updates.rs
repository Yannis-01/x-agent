//! Values published by the product update facade.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleasePackage {
    pub version: String,
    pub package_type: String,
    pub download_url: String,
    pub signature_url: Option<String>,
    pub package_name: String,
    pub tag: Option<String>,
    pub create_time: Option<String>,
    pub commit_id: Option<String>,
    pub build_time: Option<String>,
    pub sha256: Option<String>,
    pub gray_group: Option<String>,
    pub release_notes: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateKind {
    Available,
    Forced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateOffer {
    pub kind: UpdateKind,
    pub package: ReleasePackage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub current_version: String,
    pub offer: Option<UpdateOffer>,
    pub offer_id: Option<String>,
    pub disabled_at: Option<String>,
    pub staged_version: Option<String>,
    pub staged_commit_id: Option<String>,
    pub staged_sha256: Option<String>,
    /// The force source confirmed that no applicable forced update remains.
    pub force_update_cleared: bool,
    /// Core will prepare the forced offer through its silent updater.
    pub background_preparation: bool,
    pub silent_update_failed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessResult {
    pub accessible: bool,
    pub current_version: Option<String>,
    pub denied_reason: Option<String>,
    pub required_upgrade_version: Option<String>,
    pub rollback_package: Option<ReleasePackage>,
    pub latest_packages: Option<Vec<ReleasePackage>>,
}

impl AccessResult {
    pub fn open() -> Self {
        Self {
            accessible: true,
            current_version: None,
            denied_reason: None,
            required_upgrade_version: None,
            rollback_package: None,
            latest_packages: None,
        }
    }
}

#[derive(Debug)]
pub struct DownloadInput {
    pub url: String,
    pub sha256: Option<String>,
    pub dest_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadReceipt {
    pub local_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallInput {
    pub local_path: String,
}

#[derive(Debug)]
pub struct ApplyInput {
    pub offer_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallResult {
    pub installed_version: String,
    pub previous_version: Option<String>,
    pub activated: bool,
    pub should_exit: bool,
}

#[derive(Clone, Debug)]
pub enum TransferEvent<T> {
    Progress { downloaded: u64, total: Option<u64> },
    Complete(Result<T, UpdateError>),
}

pub type DownloadFrame = TransferEvent<DownloadReceipt>;
pub type PrepareFrame = TransferEvent<InstallResult>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    Unconfigured,
    Unavailable,
    Network,
    NoOffer,
    OfferChanged,
    InvalidRequest,
    UnsupportedPackage,
    StateConflict,
    AccessDenied,
    Timeout,
    DownloadFailed,
    VerifyFailed,
    StageFailed,
    Retired,
}

impl UpdateError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unconfigured => "update_unconfigured",
            Self::Unavailable => "update_unavailable",
            Self::Network => "update_network",
            Self::NoOffer => "update_not_available",
            Self::OfferChanged => "update_offer_changed",
            Self::InvalidRequest => "invalid_update_request",
            Self::UnsupportedPackage => "unsupported_update_package",
            Self::StateConflict => "update_busy",
            Self::AccessDenied => "update_access_denied",
            Self::Timeout => "update_timeout",
            Self::DownloadFailed => "update_download_failed",
            Self::VerifyFailed => "update_verification_failed",
            Self::StageFailed => "update_stage_failed",
            Self::Retired => "update_stopping",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Unconfigured => "Product updates are not configured",
            Self::Unavailable => "The release catalog is unavailable",
            Self::Network => "The release catalog could not be reached",
            Self::NoOffer => "No eligible update is available",
            Self::OfferChanged => {
                "The update offer changed. Check and confirm the offered build again"
            }
            Self::InvalidRequest => {
                "The request does not match a selected release or active download"
            }
            Self::UnsupportedPackage => "The selected package cannot be activated by this updater",
            Self::StateConflict => "Another update operation is in progress",
            Self::AccessDenied => "Permission was denied while updating CodeAgent",
            Self::Timeout => "The update operation timed out",
            Self::DownloadFailed => "The update archive could not be downloaded",
            Self::VerifyFailed => "The update failed signature, checksum, or build verification",
            Self::StageFailed => "The signed update could not be staged",
            Self::Retired => "The update service is stopping",
        }
    }
}
