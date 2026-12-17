use crate::{CredentialError, DeviceCredentials};

#[derive(Debug, thiserror::Error)]
pub enum LocalDeviceRevocationError {
    #[error("device revocation requires confirmation")]
    ConfirmationRequired,
    #[error(transparent)]
    Credential(#[from] CredentialError),
}

/// Revoke a local device after the caller has verified the trusted launcher.
/// Missing and already-revoked devices both count as success.
pub fn revoke_local_device(
    credentials: Option<&DeviceCredentials>,
    device_id: &str,
    confirmed: bool,
) -> Result<(), LocalDeviceRevocationError> {
    if !confirmed {
        return Err(LocalDeviceRevocationError::ConfirmationRequired);
    }
    credentials
        .ok_or(CredentialError::ServiceUnavailable)?
        .revoke_local_device(device_id)?;
    Ok(())
}
