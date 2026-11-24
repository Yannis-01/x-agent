//! 原生运维短期凭据的内存摘要、期限和系统凭据发布。

use axum::http::{HeaderMap, header};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(300);
const RENEW_AFTER: Duration = Duration::from_secs(240);
const RETRY_AFTER: Duration = Duration::from_secs(15);

pub(super) type PublishOperatorToken =
    dyn Fn(SocketAddr, &str, i64) -> io::Result<()> + Send + Sync;

#[derive(Clone)]
pub(super) struct ScopedOperatorToken {
    address: SocketAddr,
    tokens: Arc<Mutex<Tokens>>,
    _instance_lock: Arc<File>,
}

#[derive(Default)]
struct Tokens {
    current: Option<Token>,
    previous: Option<Token>,
    publishing: Option<Token>,
}

#[derive(Clone, Copy)]
struct Token {
    digest: [u8; 32],
    expires: Instant,
    unix_expires: u64,
}

impl ScopedOperatorToken {
    pub(super) fn new(address: SocketAddr, lease: Arc<File>) -> Self {
        Self {
            address,
            tokens: Arc::default(),
            _instance_lock: lease,
        }
    }

    /// 各业务入口先确认自身的原生路由边界，再独立验证对应凭据。
    pub(super) fn authorizes(&self, headers: &HeaderMap) -> bool {
        let Ok(unix_now) = unix_seconds() else {
            return false;
        };
        self.authorizes_at(headers, Instant::now(), unix_now)
    }

    fn authorizes_at(&self, headers: &HeaderMap, now: Instant, unix_now: u64) -> bool {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let Some(secret) = values
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
        else {
            return false;
        };
        if values.next().is_some() || secret.len() != 64 {
            return false;
        }
        let candidate: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        self.tokens.lock().is_ok_and(|slots| {
            [slots.current, slots.previous, slots.publishing]
                .into_iter()
                .flatten()
                // 单调时钟限制回拨，UTC 期限覆盖休眠后的凭据失效。
                .any(|token| {
                    token.expires > now
                        && token.unix_expires > unix_now
                        && bool::from(token.digest.ct_eq(&candidate))
                })
        })
    }

    pub(super) async fn refresh(
        self,
        mut stop: watch::Receiver<bool>,
        purpose: &'static str,
        publish: Arc<PublishOperatorToken>,
    ) {
        let mut delay = Duration::ZERO;
        while !*stop.borrow() {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                () = tokio::time::sleep(delay) => {}
            }
            let issuer = self.clone();
            let publish = Arc::clone(&publish);
            let issued = tokio::task::spawn_blocking(move || {
                issuer.renew_with(|address, value, expiry| publish(address, value, expiry))
            })
            .await;
            delay = if matches!(issued, Ok(Ok(()))) {
                RENEW_AFTER
            } else {
                tracing::warn!(purpose, "could not publish scoped operator credential");
                RETRY_AFTER
            };
        }
    }

    pub(super) fn renew_with(
        &self,
        publish: impl FnOnce(SocketAddr, &str, i64) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut random = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *random).map_err(io::Error::other)?;
        let value = Zeroizing::new(hex::encode(random.as_slice()));
        let unix_expires = unix_seconds()?
            .checked_add(TTL.as_secs())
            .ok_or_else(unavailable)?;
        let expires_at = i64::try_from(unix_expires).map_err(io::Error::other)?;
        let token = Token {
            digest: Sha256::digest(value.as_bytes()).into(),
            expires: Instant::now() + TTL,
            unix_expires,
        };
        // 系统凭据一旦可读，候选摘要已能鉴权。发布失败则撤回候选。
        self.tokens.lock().map_err(|_| unavailable())?.publishing = Some(token);
        let result = publish(self.address, &value, expires_at);
        let mut slots = self.tokens.lock().map_err(|_| unavailable())?;
        slots.publishing = None;
        if result.is_ok() {
            slots.previous = slots.current.replace(token);
        }
        result
    }
}

fn unavailable() -> io::Error {
    io::Error::other("scoped operator credential unavailable")
}

fn unix_seconds() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(io::Error::other)
}

#[cfg(test)]
#[path = "../../tests/unit/service/scoped_operator_token/tests.rs"]
mod tests;
