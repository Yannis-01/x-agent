//! 沙箱配置里的网络规则：是否允许联网，以及允许访问的域名。
use super::super::source::{RestrictionContext, RestrictionSource};
use sandbox_execution_contracts::{FileRestrictions, NetworkRestrictions, Restrictions};

/// 不允许联网时完全禁止；允许联网且有域名时只允许这些域名；否则不限制。
pub struct SandboxNetwork;

impl RestrictionSource for SandboxNetwork {
    fn contribute(&self, context: &RestrictionContext<'_>) -> Restrictions {
        let settings = context.settings;
        let network = if !settings.network_enabled {
            NetworkRestrictions::offline()
        } else if settings.allowed_domains.is_empty() {
            NetworkRestrictions::unrestricted()
        } else {
            NetworkRestrictions::allowlist(settings.allowed_domains.clone())
        };
        Restrictions {
            filesystem: FileRestrictions::default(),
            network,
        }
    }
}