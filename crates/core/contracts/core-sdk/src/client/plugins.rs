//! 已安装插件清单的只读 HTTP 入口。

use super::Client;
use crate::{ClientError, wire::is_lower_hex_digest};
use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PluginInventory {
    pub configured: bool,
    pub verified: Vec<InstalledPlugin>,
    pub rejected: Vec<PluginRejection>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct InstalledPlugin {
    pub receipt: PluginInstallReceipt,
    pub manifest: InstalledPluginManifest,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PluginInstallReceipt {
    pub receipt_version: u32,
    pub source: String,
    pub plugin_id: String,
    pub version: String,
    pub publisher_id: String,
    pub key_id: String,
    pub runtime_kind: String,
    pub target_platforms: Vec<String>,
    pub manifest_sha256: String,
    pub package_sha256: String,
    pub signature_sha256: String,
    pub artifact_sha256: String,
}

/// 公开清单的绑定字段及保留展示的其他 Manifest 属性。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct InstalledPluginManifest {
    pub manifest_version: u32,
    pub plugin_id: String,
    pub plugin_version: String,
    pub publisher_id: String,
    pub key_id: String,
    pub runtime_kind: String,
    pub target_platforms: Vec<String>,
    pub artifact_sha256: String,
    #[serde(flatten)]
    pub details: Map<String, Value>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PluginRejection {
    /// 目录键可用于定位条目，公开协议使用摘要代替安装路径。
    pub directory_key: String,
    /// 保留服务端的稳定原因码，以便识别新增的诊断类型。
    pub kind: String,
    /// 已撤销签名版本的公开身份。普通损坏诊断不包含插件身份。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation: Option<PluginRevocationView>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PluginRevocationView {
    pub plugin_id: String,
    pub version: String,
    pub package_sha256: String,
    pub revoked_at_unix_seconds: i64,
}

impl Client {
    /// 获取服务端按当前签名信任根验证的安装清单。
    pub async fn list_plugins(&self) -> Result<PluginInventory, ClientError> {
        let report: PluginInventory = self
            .transport
            .json(Method::GET, "/api/v1/plugins", None)
            .await?;
        if !report.configured && (!report.verified.is_empty() || !report.rejected.is_empty()) {
            return Err(ClientError::Protocol(
                "unconfigured plugin inventory contains entries",
            ));
        }
        for plugin in &report.verified {
            plugin.verify_binding()?;
        }
        for rejection in &report.rejected {
            rejection.verify_redaction()?;
        }
        Ok(report)
    }
}

impl InstalledPlugin {
    fn verify_binding(&self) -> Result<(), ClientError> {
        let receipt = &self.receipt;
        let manifest = &self.manifest;
        if receipt.plugin_id != manifest.plugin_id
            || receipt.version != manifest.plugin_version
            || receipt.publisher_id != manifest.publisher_id
            || receipt.key_id != manifest.key_id
            || receipt.runtime_kind != manifest.runtime_kind
            || receipt.target_platforms != manifest.target_platforms
            || !receipt
                .artifact_sha256
                .eq_ignore_ascii_case(&manifest.artifact_sha256)
        {
            return Err(ClientError::Protocol(
                "plugin receipt does not match its manifest",
            ));
        }
        // 服务端对包及签名负责验签。客户端检查公开回执中的摘要格式与清单绑定。
        if ![
            &receipt.manifest_sha256,
            &receipt.package_sha256,
            &receipt.signature_sha256,
            &receipt.artifact_sha256,
        ]
        .into_iter()
        .all(|digest| is_lower_hex_digest(digest))
        {
            return Err(ClientError::Protocol("invalid plugin receipt digest"));
        }
        Ok(())
    }
}

impl PluginRejection {
    fn verify_redaction(&self) -> Result<(), ClientError> {
        if !self
            .directory_key
            .strip_prefix("plugin-")
            .is_some_and(is_lower_hex_digest)
            || self.kind.is_empty()
            || !self
                .kind
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(ClientError::Protocol("invalid plugin inventory diagnosis"));
        }
        if let Some(view) = &self.revocation
            && (self.kind != "revoked"
                || !is_lower_hex_digest(&view.package_sha256)
                || view.revoked_at_unix_seconds <= 0
                || [&view.plugin_id, &view.version].into_iter().any(|value| {
                    value.trim().is_empty()
                        || value.len() > 128
                        || value.chars().any(char::is_control)
                }))
        {
            return Err(ClientError::Protocol("invalid plugin revocation identity"));
        }
        Ok(())
    }
}
