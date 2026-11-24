//! 浏览器一次性引导状态。只保存摘要，重启后自动失效。

use super::{
    CredentialError, DeviceCredentials, DevicePrincipal, IssuedToken, SECRET_BYTES, TokenScope,
    random_bytes, random_hex, token_digest, unix_now, valid_secret, valid_token_ttl,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, hash_map::Entry},
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub const BROWSER_NONCE_TTL: Duration = Duration::from_secs(60);
const MAX_PENDING_NONCES: usize = 256;

/// 仅在签发时返回引导原文，在回环 POST 请求的正文中提交。
pub struct IssuedBrowserNonce {
    pub device_id: String,
    pub expires_at: i64,
    secret: Zeroizing<String>,
}

impl IssuedBrowserNonce {
    pub fn expose_secret(&self) -> &str {
        &self.secret
    }
}

impl fmt::Debug for IssuedBrowserNonce {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_struct("IssuedBrowserNonce")
            .field("device_id", &self.device_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

struct PendingNonce {
    issuer_digest: String,
    device_id: String,
    origin: String,
    scopes: Vec<TokenScope>,
    token_ttl: Duration,
    issued_at: i64,
    expires_at: i64,
    deadline: Instant,
}

#[derive(Clone)]
pub(super) struct BrowserBootstrap {
    pending: Arc<Mutex<HashMap<String, PendingNonce>>>,
    csrf_key: [u8; 32],
}

impl BrowserBootstrap {
    pub(super) fn new() -> Result<Self, CredentialError> {
        Ok(Self {
            pending: Arc::default(),
            csrf_key: random_bytes::<32>()?,
        })
    }

    fn pending(&self) -> Result<MutexGuard<'_, HashMap<String, PendingNonce>>, CredentialError> {
        self.pending
            .lock()
            .map_err(|_| CredentialError::BrowserBootstrapUnavailable)
    }
}

impl DeviceCredentials {
    /// 启动器需要当前实例的 Bootstrap 权限，并具备浏览器将得到的每项权限。
    pub fn issue_browser_nonce(
        &self,
        launcher_token: &str,
        origin: &str,
        scopes: &[TokenScope],
        token_ttl: Duration,
    ) -> Result<Option<IssuedBrowserNonce>, CredentialError> {
        self.issue_browser_nonce_at(launcher_token, origin, scopes, token_ttl, unix_now()?)
    }

    /// 只有原设备和 Origin 能消费引导。消费成功后只返回一次短期令牌。
    pub fn redeem_browser_nonce(
        &self,
        nonce: &str,
        device_id: &str,
        origin: &str,
    ) -> Result<Option<IssuedToken>, CredentialError> {
        self.redeem_browser_nonce_at(nonce, device_id, origin, unix_now()?)
    }

    /// 回环兑换成功后为该会话生成独立的 CSRF proof。
    pub fn browser_csrf_proof(&self, secret: &str) -> String {
        hex::encode(self.csrf_tag(secret))
    }

    /// 先验证请求的身份与写权限，再校验此 proof。
    pub fn verify_browser_csrf(&self, secret: &str, proof: &str) -> bool {
        let mut provided = [0_u8; 32];
        if !self.is_active()
            || !valid_secret(secret)
            || hex::decode_to_slice(proof, &mut provided).is_err()
        {
            return false;
        }
        bool::from(self.csrf_tag(secret).ct_eq(&provided))
    }

    fn csrf_tag(&self, secret: &str) -> [u8; 32] {
        hmac_sha256(
            &self.browser.csrf_key,
            b"CodeAgent browser CSRF v1\0",
            secret.as_bytes(),
        )
    }

    fn issue_browser_nonce_at(
        &self,
        launcher_token: &str,
        origin: &str,
        scopes: &[TokenScope],
        token_ttl: Duration,
        now: i64,
    ) -> Result<Option<IssuedBrowserNonce>, CredentialError> {
        self.require_active()?;
        if !valid_secret(launcher_token) {
            return Ok(None);
        }
        let issuer_digest = token_digest(launcher_token);
        let Some(issuer) = self
            .principal_at(&issuer_digest, now)?
            .filter(|issuer| issuer.scopes.contains(&TokenScope::Bootstrap))
        else {
            return Ok(None);
        };
        if !valid_browser_origin(origin) {
            return Err(CredentialError::InvalidBrowserOrigin);
        }
        if scopes.is_empty()
            || scopes.contains(&TokenScope::Bootstrap)
            || scopes.contains(&TokenScope::Approve)
            || !valid_token_ttl(token_ttl)
        {
            return Err(CredentialError::InvalidTokenParameters);
        }
        if !can_delegate(&issuer, scopes) {
            return Ok(None);
        }
        let expires_at = now
            .checked_add(BROWSER_NONCE_TTL.as_secs() as i64)
            .ok_or(CredentialError::ClockUnavailable)?
            .min(issuer.expires_at);
        let monotonic_now = Instant::now();
        let deadline = monotonic_now
            .checked_add(Duration::from_secs((expires_at - now) as u64))
            .ok_or(CredentialError::ClockUnavailable)?;
        let secret = Zeroizing::new(random_hex::<SECRET_BYTES>()?);
        let mut pending = self.browser.pending()?;
        self.require_active()?;
        pending.retain(|_, nonce| nonce.expires_at > now && nonce.deadline > monotonic_now);
        if pending.len() >= MAX_PENDING_NONCES {
            return Err(CredentialError::BrowserBootstrapUnavailable);
        }
        let Entry::Vacant(slot) = pending.entry(nonce_digest(&secret)) else {
            return Err(CredentialError::EntropyUnavailable);
        };
        slot.insert(PendingNonce {
            issuer_digest,
            device_id: issuer.device_id.clone(),
            origin: origin.to_owned(),
            scopes: [TokenScope::Read, TokenScope::Write]
                .into_iter()
                .filter(|scope| scopes.contains(scope))
                .collect(),
            token_ttl,
            issued_at: now,
            expires_at,
            deadline,
        });
        Ok(Some(IssuedBrowserNonce {
            device_id: issuer.device_id,
            expires_at,
            secret,
        }))
    }

    fn redeem_browser_nonce_at(
        &self,
        nonce: &str,
        device_id: &str,
        origin: &str,
        now: i64,
    ) -> Result<Option<IssuedToken>, CredentialError> {
        self.require_active()?;
        if !valid_secret(nonce) {
            return Ok(None);
        }
        let digest = nonce_digest(nonce);
        let entry = {
            let monotonic_now = Instant::now();
            let mut pending = self.browser.pending()?;
            self.require_active()?;
            pending.retain(|_, nonce| nonce.expires_at > now && nonce.deadline > monotonic_now);
            if !pending.get(&digest).is_some_and(|entry| {
                entry.device_id == device_id && entry.origin == origin && entry.issued_at <= now
            }) {
                return Ok(None);
            }
            // 检查绑定后即从共享状态消费。并发兑付最多一个进入数据库签发。
            pending.remove(&digest)
        };
        let Some(entry) = entry else { return Ok(None) };
        let Some(issuer) = self
            .principal_at(&entry.issuer_digest, now)?
            .filter(|issuer| issuer.device_id == device_id && can_delegate(issuer, &entry.scopes))
        else {
            return Ok(None);
        };
        let remaining = Duration::from_secs((issuer.expires_at - now) as u64);
        match self.issue_at(
            device_id,
            &entry.scopes,
            entry.token_ttl.min(remaining),
            now,
        ) {
            Ok(token) => Ok(Some(token)),
            Err(CredentialError::DeviceUnavailable) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn can_delegate(issuer: &DevicePrincipal, scopes: &[TokenScope]) -> bool {
    issuer.scopes.contains(&TokenScope::Bootstrap)
        && scopes.iter().all(|scope| issuer.scopes.contains(scope))
}

fn valid_browser_origin(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    if matches!(authority, "127.0.0.1" | "[::1]") {
        return true;
    }
    authority.parse::<SocketAddr>().is_ok_and(|addr| {
        matches!(
            addr.ip(),
            IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST)
        ) && addr.port() != 0
            && addr.port() != 80
            && addr.to_string() == authority
    })
}

fn nonce_digest(secret: &str) -> String {
    hex::encode(
        Sha256::new()
            .chain_update(b"CodeAgent browser nonce v1\0")
            .chain_update(secret.as_bytes())
            .finalize(),
    )
}

fn hmac_sha256(key: &[u8; 32], domain: &[u8], value: &[u8]) -> [u8; 32] {
    // RFC 2104，使用 SHA-256 的 64 字节块与独立随机密钥。
    let mut inner = [0x36_u8; 64];
    let mut outer = [0x5c_u8; 64];
    for ((inner_byte, outer_byte), key_byte) in inner.iter_mut().zip(&mut outer).zip(key) {
        *inner_byte ^= key_byte;
        *outer_byte ^= key_byte;
    }
    let inner_hash = Sha256::new()
        .chain_update(inner)
        .chain_update(domain)
        .chain_update(value)
        .finalize();
    Sha256::new()
        .chain_update(outer)
        .chain_update(inner_hash)
        .finalize()
        .into()
}

#[cfg(test)]
#[path = "../../tests/unit/device_credentials/browser/tests.rs"]
mod tests;
