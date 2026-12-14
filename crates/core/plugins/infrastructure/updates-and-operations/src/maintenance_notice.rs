//! 维护告警台账的数据模型、代次推进与通知投影。
//!
//! 文件读写、目录权限与实例锁由宿主持有；这里只处理已读取的字节和纯数据判定。

use sdk_integration_contracts::{InboxNotification, NotificationAckReceipt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub const MAX_BYTES: usize = 1024 * 1024;
pub const RETENTION_SECONDS: i64 = 90 * 24 * 3600;
const SUBJECT: &str = "local-user";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    version: u32,
    active: Option<Incident>,
    history: Vec<Incident>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Incident {
    generation: String,
    entered_at: i64,
    #[serde(default, skip_serializing_if = "IncidentKind::is_startup")]
    kind: IncidentKind,
    confirmation: Option<Confirmation>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum IncidentKind {
    #[default]
    Startup,
    PrimaryStorage,
}

impl IncidentKind {
    fn is_startup(&self) -> bool {
        matches!(self, Self::Startup)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    subject_id: String,
    request_digest: String,
    key_digest: String,
    at: i64,
}

#[derive(Debug)]
pub enum AcknowledgeError {
    Storage(io::Error),
    Conflict,
    NotFound,
}

impl From<io::Error> for AcknowledgeError {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

pub struct Acknowledgement {
    pub receipt: NotificationAckReceipt,
    /// 为 `true` 表示台账已变更，调用方必须持久化；否则只需重新确认目录同步。
    pub changed: bool,
}

impl Ledger {
    pub fn empty() -> Self {
        Self {
            version: 1,
            active: None,
            history: Vec::new(),
        }
    }

    /// 校验并解析台账。历史条目必须带确认审计，活动条目按代次字段校验。
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(invalid_data());
        }
        let ledger: Ledger = serde_json::from_slice(bytes).map_err(|_| invalid_data())?;
        if ledger.version != 1
            || !ledger.active.as_ref().is_none_or(Incident::valid)
            || !ledger
                .history
                .iter()
                .all(|item| item.confirmation.is_some() && item.valid())
        {
            return Err(invalid_data());
        }
        Ok(ledger)
    }

    pub fn active_generation(&self) -> Option<&str> {
        self.active.as_ref().map(|item| item.generation.as_str())
    }

    pub fn to_vec(&self) -> io::Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() >= MAX_BYTES {
            return Err(invalid_data());
        }
        Ok(bytes)
    }

    /// 推进维护代次：清理过期审计、按需归档旧事故并建立当前事故。
    pub fn reconcile(
        &mut self,
        maintenance: bool,
        primary_fault: Option<&str>,
        now: i64,
        new_generation: impl FnOnce() -> io::Result<String>,
    ) -> io::Result<bool> {
        let old_history_len = self.history.len();
        self.history.retain(|item| {
            item.confirmation
                .as_ref()
                .is_some_and(|ack| ack.at.saturating_add(RETENTION_SECONDS) > now)
        });
        let mut changed = self.history.len() != old_history_len;
        // 每次运行故障建立新代次，即使健康启动未能归档上一事故。只有同一次发布重试复用代次。
        let replace_stale = primary_fault.is_some_and(|epoch| {
            self.active
                .as_ref()
                .is_some_and(|active| active.generation != epoch || active.kind.is_startup())
        });
        if (!maintenance || replace_stale)
            && let Some(last) = self.active.take()
        {
            if last
                .confirmation
                .as_ref()
                .is_some_and(|ack| ack.at.saturating_add(RETENTION_SECONDS) > now)
            {
                self.history.push(last);
            }
            changed = true;
        }
        if maintenance && self.active.is_none() {
            let (generation, kind) = match primary_fault {
                Some(epoch) => (epoch.to_owned(), IncidentKind::PrimaryStorage),
                None => (new_generation()?, IncidentKind::Startup),
            };
            self.active = Some(Incident {
                generation,
                entered_at: now,
                kind,
                confirmation: None,
            });
            changed = true;
        }
        Ok(changed)
    }

    pub fn pending(&self, generation: &str) -> io::Result<Option<InboxNotification>> {
        let incident = self
            .active
            .as_ref()
            .filter(|item| item.generation == generation)
            .ok_or_else(invalid_data)?;
        if incident.confirmation.is_some() {
            return Ok(None);
        }
        let (severity, title, suggested_action) = match incident.kind {
            IncidentKind::Startup => (
                "warning",
                "服务进入只读维护状态",
                "查看恢复报告并处理存储异常",
            ),
            IncidentKind::PrimaryStorage => (
                "p1",
                "主存储异常，服务进入只读维护",
                "检查本机存储和备份，再重启服务进入恢复流程",
            ),
        };
        Ok(Some(InboxNotification {
            notification_id: incident.notification_id(),
            event_id: incident.event_id(),
            session_id: None,
            turn_id: None,
            category: "maintenance".into(),
            state: "pending".into(),
            occurred_at: timestamp(incident.entered_at)?,
            resource_version: 0,
            severity,
            title,
            suggested_action,
        }))
    }

    /// 确认当前告警。精确重试只补做目录同步，重复使用幂等键按冲突处理。
    pub fn acknowledge(
        &mut self,
        generation: &str,
        notification_id: &str,
        event_id: &str,
        resource_version: i64,
        request_id: &str,
        idempotency_key: &str,
    ) -> Result<Acknowledgement, AcknowledgeError> {
        let incident = self
            .active
            .as_mut()
            .filter(|item| item.generation == generation)
            .ok_or_else(|| AcknowledgeError::Storage(invalid_data()))?;
        if incident.notification_id() != notification_id {
            return Err(AcknowledgeError::NotFound);
        }
        if incident.event_id() != event_id || resource_version != 0 {
            return Err(AcknowledgeError::Conflict);
        }
        let key = digest(idempotency_key);
        if self.history.iter().any(|past| {
            past.confirmation
                .as_ref()
                .is_some_and(|ack| ack.key_digest == key)
        }) {
            return Err(AcknowledgeError::Conflict);
        }
        let receipt = |at| -> io::Result<NotificationAckReceipt> {
            Ok(NotificationAckReceipt {
                notification_id: notification_id.to_owned(),
                event_id: event_id.to_owned(),
                state: "acknowledged",
                resource_version,
                acknowledged_at: timestamp(at)?,
            })
        };
        if let Some(ack) = &incident.confirmation {
            // 原子替换后父目录同步失败时，精确重试也会再次完成同步再返回回执。
            return receipt(ack.at)
                .map(|receipt| Acknowledgement {
                    receipt,
                    changed: false,
                })
                .map_err(Into::into);
        }
        let now = OffsetDateTime::now_utc()
            .unix_timestamp()
            .max(incident.entered_at);
        incident.confirmation = Some(Confirmation {
            subject_id: SUBJECT.to_owned(),
            request_digest: digest(request_id),
            key_digest: key,
            at: now,
        });
        // 告警状态和审计回执原子发布。确认入口不能变更维护状态或恢复选择。
        receipt(now)
            .map(|receipt| Acknowledgement {
                receipt,
                changed: true,
            })
            .map_err(Into::into)
    }
}

pub fn allocate_generation() -> io::Result<String> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    Ok(hex::encode(nonce))
}

impl Incident {
    fn notification_id(&self) -> String {
        format!("notice-maintenance-{}", self.generation)
    }

    fn event_id(&self) -> String {
        format!("maintenance-{}", self.generation)
    }

    fn valid(&self) -> bool {
        valid_hex(&self.generation, 32)
            && timestamp(self.entered_at).is_ok()
            && self.confirmation.as_ref().is_none_or(|ack| {
                ack.subject_id == SUBJECT
                    && ack.at >= self.entered_at
                    && timestamp(ack.at).is_ok()
                    && valid_hex(&ack.request_digest, 64)
                    && valid_hex(&ack.key_digest, 64)
            })
    }
}

fn valid_hex(input: &str, len: usize) -> bool {
    input.len() == len
        && input
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn timestamp(epoch: i64) -> io::Result<String> {
    OffsetDateTime::from_unix_timestamp(epoch)
        .map_err(io::Error::other)?
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn invalid_data() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid maintenance notification ledger",
    )
}
