//! 读取详设中的权限分组，并保留历史 Manifest 的签名表示。

use super::PermissionSet;
use serde::{Deserialize, Deserializer};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FlatPermissions {
    filesystem_read: Vec<String>,
    filesystem_write: Vec<String>,
    network_allow: Vec<String>,
    process_spawn: bool,
    secrets: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GroupedPermissions {
    filesystem: FilesystemPermissions,
    network: NetworkPermissions,
    process: ProcessPermissions,
    secrets: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FilesystemPermissions {
    read: Vec<String>,
    write: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct NetworkPermissions {
    allow: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProcessPermissions {
    spawn: bool,
}

impl<'de> Deserialize<'de> for PermissionSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum ManifestPermissions {
            Grouped(GroupedPermissions),
            Flat(FlatPermissions),
        }

        // 两种形状分别拒绝未知字段，混用会失败，签名仍使用唯一的扁平表示。
        let permissions = ManifestPermissions::deserialize(deserializer)?;
        Ok(match permissions {
            ManifestPermissions::Grouped(grouped) => Self {
                filesystem_read: grouped.filesystem.read,
                filesystem_write: grouped.filesystem.write,
                network_allow: grouped.network.allow,
                process_spawn: grouped.process.spawn,
                secrets: grouped.secrets,
            },
            ManifestPermissions::Flat(flat) => Self {
                filesystem_read: flat.filesystem_read,
                filesystem_write: flat.filesystem_write,
                network_allow: flat.network_allow,
                process_spawn: flat.process_spawn,
                secrets: flat.secrets,
            },
        })
    }
}
