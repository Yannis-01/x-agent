use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BugLogMetadata {
    pub session_id: String,
    pub user_id: String,
    pub bug_type: String,
    pub model: String,
    pub start_time: String,
    pub last_updated: String,
    pub description: String,
    pub responsible_team: String,
    pub platform: String,
    pub user_env: String,
    pub report_type: String,
    pub client_type: String,
    pub version: String,
    pub file_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_cause: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solution: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BugLogUploadResult {
    pub ok: bool,
    pub part_count: u32,
    pub total_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<BugLogUploadError>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BugLogUploadError {
    pub phase: BugLogPhase,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part_number: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BugLogPhase {
    Init,
    UploadPart,
    Complete,
    Timeout,
    #[serde(rename = "file-read")]
    FileRead,
}

pub type BugLogUploader =
    Arc<dyn Fn(PathBuf, BugLogMetadata) -> BoxFuture<'static, BugLogUploadResult> + Send + Sync>;
static UPLOADER: Mutex<Option<BugLogUploader>> = Mutex::new(None);

pub fn set_bug_log_uploader(uploader: Option<BugLogUploader>) {
    let previous = UPLOADER
        .lock()
        .ok()
        .and_then(|mut current| std::mem::replace(&mut *current, uploader));
    drop(previous);
}

pub async fn upload_bug_log(
    zip_path: impl Into<PathBuf>,
    metadata: BugLogMetadata,
) -> BugLogUploadResult {
    let uploader = UPLOADER.lock().ok().and_then(|current| current.clone());
    if let Some(uploader) = uploader {
        return uploader(zip_path.into(), metadata).await;
    }
    BugLogUploadResult {
        ok: false,
        part_count: 0,
        total_bytes: 0,
        error: Some(BugLogUploadError {
            phase: BugLogPhase::Init,
            message: "bugLog upload provider not configured".into(),
            http_status: None,
            part_number: None,
        }),
    }
}

pub fn has_bug_log_uploader() -> bool {
    UPLOADER.lock().is_ok_and(|uploader| uploader.is_some())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownBugType {
    Garble,
    Stall,
    Crash,
    Error,
}

impl KnownBugType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Garble => "\u{4e71}\u{7801}",
            Self::Stall => "\u{5361}\u{6b7b}",
            Self::Crash => "\u{5d29}\u{6e83}",
            Self::Error => "\u{9519}\u{8bef}",
        }
    }
}
