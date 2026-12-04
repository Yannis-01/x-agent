use crate::{ManifestError, PluginManifest, RuntimeKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IsolationKind {
    Wasm,
    Worker,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IsolationProfile {
    pub kind: IsolationKind,
    pub memory_bytes: u64,
    pub fuel: u64,
    pub concurrency: u32,
    pub deadline_seconds: u64,
}

impl IsolationProfile {
    /// 把 Manifest 的资源限制转换为 Host 可执行的隔离配置。
    pub fn from_manifest(manifest: &PluginManifest) -> Result<Self, ManifestError> {
        let kind = match manifest.runtime_kind {
            RuntimeKind::Wasm => IsolationKind::Wasm,
            RuntimeKind::Worker => IsolationKind::Worker,
            RuntimeKind::Builtin => return Err(ManifestError::BuiltinPackageForbidden),
        };
        Ok(Self {
            kind,
            memory_bytes: manifest.resources.memory_bytes,
            fuel: manifest.resources.fuel,
            concurrency: manifest.resources.concurrency,
            deadline_seconds: manifest.resources.deadline_seconds,
        })
    }
}
