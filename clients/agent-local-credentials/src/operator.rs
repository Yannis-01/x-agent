//! 本机操作者按用途使用相互隔离的系统凭据槽。

use super::{
    CredentialError, SecretToken, SystemBackend, endpoint, read_at, system_reference, unix_now,
    write_at,
};
use std::net::SocketAddr;

const PLUGIN_EMERGENCY_PURPOSE: &str = "PluginEmergencyToken";

pub fn approval_token(address: SocketAddr) -> Result<Option<SecretToken>, CredentialError> {
    read_at(
        &SystemBackend,
        &operator_slot("ApprovalToken", address)?,
        unix_now()?,
    )
}

pub fn maintenance_token(address: SocketAddr) -> Result<Option<SecretToken>, CredentialError> {
    read_at(
        &SystemBackend,
        &operator_slot("MaintenanceToken", address)?,
        unix_now()?,
    )
}

pub fn save_maintenance_token(
    address: SocketAddr,
    token: &str,
    expiry: i64,
) -> Result<(), CredentialError> {
    save_operator_token("MaintenanceToken", address, token, expiry)
}

pub fn save_approval_token(
    address: SocketAddr,
    token: &str,
    expiry: i64,
) -> Result<(), CredentialError> {
    save_operator_token("ApprovalToken", address, token, expiry)
}

pub fn approval_device_reference(address: SocketAddr) -> Result<String, CredentialError> {
    Ok(system_reference(&operator_slot("ApprovalToken", address)?))
}

pub fn plugin_token(address: SocketAddr) -> Result<Option<SecretToken>, CredentialError> {
    read_at(
        &SystemBackend,
        &operator_slot("PluginToken", address)?,
        unix_now()?,
    )
}

pub fn save_plugin_token(
    address: SocketAddr,
    token: &str,
    expiry: i64,
) -> Result<(), CredentialError> {
    save_operator_token("PluginToken", address, token, expiry)
}

pub fn plugin_device_reference(address: SocketAddr) -> Result<String, CredentialError> {
    Ok(system_reference(&operator_slot("PluginToken", address)?))
}

/// 读取监听地址对应的紧急撤销凭据。
pub fn plugin_emergency_token(address: SocketAddr) -> Result<Option<SecretToken>, CredentialError> {
    read_at(
        &SystemBackend,
        &operator_slot(PLUGIN_EMERGENCY_PURPOSE, address)?,
        unix_now()?,
    )
}

/// 托管进程发布独立令牌，并在同一记录中保存到期时间。
pub fn save_plugin_emergency_token(
    address: SocketAddr,
    token: &str,
    expiry: i64,
) -> Result<(), CredentialError> {
    save_operator_token(PLUGIN_EMERGENCY_PURPOSE, address, token, expiry)
}

pub fn profile_token(address: SocketAddr) -> Result<Option<SecretToken>, CredentialError> {
    read_at(
        &SystemBackend,
        &operator_slot("ProfileToken", address)?,
        unix_now()?,
    )
}

pub fn save_profile_token(
    address: SocketAddr,
    token: &str,
    expiry: i64,
) -> Result<(), CredentialError> {
    save_operator_token("ProfileToken", address, token, expiry)
}

pub fn profile_device_reference(address: SocketAddr) -> Result<String, CredentialError> {
    Ok(system_reference(&operator_slot("ProfileToken", address)?))
}

pub fn browser_bootstrap_token(
    address: SocketAddr,
) -> Result<Option<SecretToken>, CredentialError> {
    read_at(
        &SystemBackend,
        &operator_slot("BrowserBootstrapToken", address)?,
        unix_now()?,
    )
}

pub fn save_browser_bootstrap_token(
    address: SocketAddr,
    token: &str,
    expiry: i64,
) -> Result<(), CredentialError> {
    save_operator_token("BrowserBootstrapToken", address, token, expiry)
}

pub fn browser_bootstrap_device_reference(address: SocketAddr) -> Result<String, CredentialError> {
    Ok(system_reference(&operator_slot(
        "BrowserBootstrapToken",
        address,
    )?))
}

fn save_operator_token(
    purpose: &str,
    address: SocketAddr,
    token: &str,
    expiry: i64,
) -> Result<(), CredentialError> {
    let expiry = u64::try_from(expiry).map_err(|_| CredentialError::InvalidCredential)?;
    write_at(
        &SystemBackend,
        &operator_slot(purpose, address)?,
        token,
        expiry,
        unix_now()?,
    )
}

fn operator_slot(purpose: &str, address: SocketAddr) -> Result<String, CredentialError> {
    // 操作者只从对应监听地址的专用槽读取短期令牌。
    endpoint(address)?;
    Ok(format!("CodeAgent/Operator/{purpose}/v1/{address}"))
}

#[cfg(test)]
#[path = "../tests/unit/operator/tests.rs"]
mod tests;
