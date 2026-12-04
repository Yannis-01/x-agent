//! What the plugin commands ask of the host, and the service slot that carries it.
use cordis_plugin_sdk::Service;
use std::{future::Future, io, pin::Pin, sync::Arc};

/// What a verified plugin package declares about itself.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageCheck {
    /// Identifier of the plugin inside the package.
    pub plugin_id: String,
    /// Version declared by the package.
    pub plugin_version: String,
    /// Publisher that signed the package.
    pub publisher_id: String,
    /// Runtime the package targets, such as wasm.
    pub runtime_kind: String,
    /// Digest of the verified package.
    pub package_sha256: String,
}

/// The host's verification of one package; it resolves with the result or an error.
pub type PluginCheckRun = Pin<Box<dyn Future<Output = Result<PackageCheck, io::Error>> + Send>>;

/// Verifies plugin packages on behalf of the plugin commands.
pub trait PluginCheckBackend: Send + Sync + 'static {
    /// Verify the signature and manifest of a package without installing it.
    fn verify(&self, package: Vec<u8>) -> PluginCheckRun;
}

/// Service slot the host fills so the plugin commands can verify packages.
#[derive(Clone)]
pub struct PluginCheckService(Arc<dyn PluginCheckBackend>);

impl PluginCheckService {
    /// Publish the host's backend.
    pub fn new(backend: impl PluginCheckBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn PluginCheckBackend>) -> Self {
        Self(backend)
    }
    /// Verify one package.
    pub fn verify(&self, package: Vec<u8>) -> PluginCheckRun {
        let backend = self.0.clone();
        Box::pin(async move { backend.verify(package).await })
    }
}

impl Service for PluginCheckService {
    const NAME: &'static str = "codeagent.cli.plugin-check";
}
