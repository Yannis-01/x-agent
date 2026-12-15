use core_contracts::{ModelAdapterIdentity, ModelRouteScope};
use sha2::{Digest, Sha256};

/// Apply the same scope binding when publishing a route and checking its call defaults.
pub fn scope_adapter_identity(
    identity: &mut ModelAdapterIdentity,
    scope: &ModelRouteScope,
    provider_id: &str,
) {
    for part in [&mut identity.approval, &mut identity.text]
        .into_iter()
        .flatten()
    {
        part.config_digest = scoped_digest(scope, provider_id, part.config_digest);
    }
}

fn scoped_digest(scope: &ModelRouteScope, provider_id: &str, original: [u8; 32]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"codeagent-model-scope-v1");
    for part in [
        &scope.owner_id,
        scope.workspace_id.as_deref().unwrap_or(""),
        provider_id,
    ] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    digest.update(original);
    digest.finalize().into()
}
