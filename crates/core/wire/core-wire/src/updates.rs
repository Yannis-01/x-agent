use serde::{Deserialize, Serialize};

pub const FEATURE: &str = "product_updates";
pub const APPLY_FEATURE: &str = "product_update_apply";

pub const CHECK_PATH: &str = "/api/v2/update/check";
pub const DOWNLOAD_PATH: &str = "/api/v2/update/download";
pub const INSTALL_PATH: &str = "/api/v2/update/install";
pub const PREPARE_PATH: &str = "/api/v2/update/prepare";
pub const CHECK_VERSION_ACCESS_PATH: &str = "/api/v2/update/check-version-access";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckQuery {
    #[serde(default)]
    pub force_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleasePackage {
    pub package_version: String,
    pub package_type: String,
    pub download_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_url: Option<String>,
    pub package_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateKind {
    Available,
    Forced,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateOffer {
    pub kind: UpdateKind,
    pub package: ReleasePackage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateInfo>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub current_version: String,
    pub offer: Option<UpdateOffer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<String>,
    pub disabled_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_commit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force_update_cleared: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background_preparation: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub silent_update_failed: bool,
}

impl UpdateCheck {
    pub fn available_update(&self) -> Option<UpdateInfo> {
        self.update.clone().or_else(|| {
            self.offer.as_ref().map(|offer| UpdateInfo {
                version: offer.package.package_version.clone(),
                download_url: offer.package.download_url.clone(),
                sha256: offer.package.sha256.clone(),
                force: Some(offer.kind == UpdateKind::Forced),
                gray_group: None,
                release_notes: None,
            })
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gray_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionAccess {
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    pub latest_packages: Option<Vec<ReleasePackage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_package: Option<ReleasePackage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionAccessResponse {
    pub code: u16,
    pub data: VersionAccess,
}

impl VersionAccessResponse {
    pub fn into_denial(self) -> Option<VersionAccess> {
        (self.code == 200 && !self.data.allowed).then_some(self.data)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadRequest {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallRequest {
    pub local_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplyRequest {
    pub offer_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallResult {
    pub installed_version: String,
    pub previous_version: Option<String>,
    pub activated: bool,
    pub success: bool,
    pub message: String,
    pub staged: bool,
    pub should_exit: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    try_from = "Box<serde_json::value::RawValue>"
)]
pub enum UpdateFrame {
    Progress {
        percent: f64,
        downloaded: u64,
        total: u64,
    },
    Complete {
        success: bool,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        should_exit: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<InstallResult>,
    },
}

impl TryFrom<Box<serde_json::value::RawValue>> for UpdateFrame {
    type Error = serde_json::Error;

    fn try_from(raw: Box<serde_json::value::RawValue>) -> Result<Self, Self::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "snake_case")]
        enum FrameKind {
            Progress,
            Complete,
        }

        #[derive(Deserialize)]
        struct Header {
            #[serde(rename = "type")]
            kind: FrameKind,
        }

        #[derive(Deserialize)]
        struct Progress {
            percent: f64,
            downloaded: u64,
            total: u64,
        }

        #[derive(Deserialize)]
        struct Complete {
            success: bool,
            message: String,
            error_code: Option<String>,
            local_path: Option<String>,
            should_exit: Option<bool>,
            receipt: Option<InstallResult>,
        }

        // Decode the selected payload directly so serde_json reads percent as f64
        // even when its arbitrary_precision feature is enabled.
        match serde_json::from_str::<Header>(raw.get())?.kind {
            FrameKind::Progress => {
                let frame: Progress = serde_json::from_str(raw.get())?;
                Ok(Self::Progress {
                    percent: frame.percent,
                    downloaded: frame.downloaded,
                    total: frame.total,
                })
            }
            FrameKind::Complete => {
                let frame: Complete = serde_json::from_str(raw.get())?;
                Ok(Self::Complete {
                    success: frame.success,
                    message: frame.message,
                    error_code: frame.error_code,
                    local_path: frame.local_path,
                    should_exit: frame.should_exit,
                    receipt: frame.receipt,
                })
            }
        }
    }
}
