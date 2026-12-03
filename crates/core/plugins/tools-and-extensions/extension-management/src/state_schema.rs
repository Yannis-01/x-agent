//! A schema can only be marked verified when read from a verified archive.
use crate::VerifiedPluginPackage;
use plugin_framework_contracts::plugin_management::StateSchema;
pub use plugin_framework_contracts::plugin_management::StateSchemaError;

/// Only the verifier-issued package can create a trusted schema.
/// ```compile_fail
/// use plugin_framework_contracts::plugin_management::PackageView;
/// use codeagent_plugin_extension_management::VerifiedStateSchema;
/// fn unsigned(view: &dyn PackageView) {
///     let _ = VerifiedStateSchema::from_package(view);
/// }
/// ```
pub struct VerifiedStateSchema(StateSchema);
impl VerifiedStateSchema {
    pub fn from_package(package: &VerifiedPluginPackage) -> Result<Self, StateSchemaError> {
        let name = &package.plugin().manifest.state_schema;
        let (_, bytes) = package
            .files()
            .find(|(path, _)| *path == name)
            .ok_or(StateSchemaError::Missing)?;
        StateSchema::parse(bytes).map(Self)
    }
    pub fn digest(&self) -> &str {
        self.0.digest()
    }
    pub fn validate(&self, bytes: &[u8]) -> Result<(), StateSchemaError> {
        self.0.validate(bytes)
    }
}
