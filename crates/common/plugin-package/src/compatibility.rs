//! 宿主 API、目标平台及动态插件协议的装配约束。

use crate::version_range::parse_range;
use plugin_framework_contracts::plugin_management::{HostCompatibilityError, PluginManifest};
use semver::Version;

#[derive(Clone, Debug)]
pub struct HostCompatibility {
    api_version: Version,
    platform: String,
    protocol_version: String,
}

impl HostCompatibility {
    pub fn api_version(&self) -> &Version {
        &self.api_version
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }

    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    pub fn new(
        api_version: &str,
        platform: &str,
        protocol_version: &str,
    ) -> Result<Self, HostCompatibilityError> {
        if platform.trim().is_empty() || protocol_version.trim().is_empty() {
            return Err(HostCompatibilityError::InvalidProfile);
        }
        let api_version =
            Version::parse(api_version).map_err(|_| HostCompatibilityError::InvalidProfile)?;
        Ok(Self {
            api_version,
            platform: platform.to_owned(),
            protocol_version: protocol_version.to_owned(),
        })
    }

    /// 所有候选版本都按宿主当前契约校验。源码构建和部署配置使用相同平台标识形式。
    pub fn check(&self, manifest: &PluginManifest) -> Result<(), HostCompatibilityError> {
        if !parse_range(&manifest.host_api_range)
            .is_ok_and(|range| range.matches(&self.api_version))
        {
            return Err(HostCompatibilityError::HostApi {
                required: manifest.host_api_range.clone(),
                actual: self.api_version.to_string(),
            });
        }
        if !manifest.target_platforms.contains(&self.platform) {
            return Err(HostCompatibilityError::TargetPlatform {
                actual: self.platform.clone(),
            });
        }
        if manifest.protocol_version != self.protocol_version {
            return Err(HostCompatibilityError::Protocol {
                plugin: manifest.protocol_version.clone(),
                host: self.protocol_version.clone(),
            });
        }
        Ok(())
    }
}

impl Default for HostCompatibility {
    fn default() -> Self {
        let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        Self::new("1.0.0", &platform, "codeagent.v1.worker").expect("valid v1 host compatibility")
    }
}
