//! 对插件命令回执使用固定字段，并验证版本推进和包身份。

use super::{
    Identity, PluginAdminIntent, PluginAdminSelection, conflict, is_file_digest, valid_text,
};
use crate::storage::{PluginStateMigration, PluginStatePin, StorageError, StorageResult};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;

const MAX_RECEIPT_BYTES: usize = 4096;

pub(super) enum Stored {
    Pending,
    Completed(String),
    Rejected(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    state: String,
    action: String,
    target_version: String,
    package_sha256: String,
    plugin_id: String,
    revision: u64,
    active_version: Option<String>,
    active_package_sha256: Option<String>,
    previous_version: Option<String>,
    previous_package_sha256: Option<String>,
}

impl Receipt {
    pub(super) fn previous(&self) -> Option<(&str, &str)> {
        self.previous_version
            .as_deref()
            .zip(self.previous_package_sha256.as_deref())
    }

    fn checked_previous(&self) -> StorageResult<Option<(&str, &str)>> {
        match (
            self.previous_version.as_deref(),
            self.previous_package_sha256.as_deref(),
        ) {
            (None, None) => Ok(None),
            (Some(version), Some(digest)) if valid_text(version, 128) && is_file_digest(digest) => {
                Ok(Some((version, digest)))
            }
            _ => Err(conflict()),
        }
    }

    fn matches_selection(
        &self,
        action: &str,
        plugin_id: &str,
        target: (&str, &str),
        revision: u64,
    ) -> bool {
        let (target_version, package_sha256) = target;
        let pin = (Some(target_version), Some(package_sha256));
        let active = (
            self.active_version.as_deref(),
            self.active_package_sha256.as_deref(),
        );
        let expected = if action == "disable" {
            (None, None)
        } else {
            pin
        };
        self.state == "applied"
            && self.action == action
            && self.target_version == target_version
            && self.package_sha256 == package_sha256
            && self.plugin_id == plugin_id
            && self.revision == revision
            && active == expected
    }
}

pub(super) fn stored(
    tx: &Transaction<'_>,
    identity: &Identity<'_>,
) -> StorageResult<Option<Stored>> {
    let found = tx
        .query_row(
            "SELECT command_digest, confirmation_digest, resulting_revision, receipt_json, rejection_code
         FROM plugin_admin_intents WHERE intent_key=?1",
            [&identity.key],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    found
        .map(|(command, confirmation, revision, response, rejection)| {
            if command != identity.command || confirmation != identity.input.confirmation_digest {
                return Err(StorageError::DuplicateIdempotency);
            }
            match (revision, response, rejection) {
                (None, None, None) => Ok(Stored::Pending),
                (None, None, Some(code)) if valid_rejection(&code) => Ok(Stored::Rejected(code)),
                (Some(revision), Some(response), None) => {
                    validate(
                        identity.input,
                        &response,
                        revision.parse().map_err(|_| conflict())?,
                    )?;
                    Ok(Stored::Completed(response))
                }
                _ => Err(conflict()),
            }
        })
        .transpose()
}

pub(super) fn validate(
    input: PluginAdminIntent<'_>,
    response: &str,
    revision: u64,
) -> StorageResult<Receipt> {
    if response.len() > MAX_RECEIPT_BYTES
        || input.expected_revision.checked_add(1) != Some(revision)
    {
        return Err(conflict());
    }
    let report: Receipt = serde_json::from_str(response).map_err(|_| conflict())?;
    let previous = report.checked_previous()?;
    if !report.matches_selection(
        input.action,
        input.plugin_id,
        (input.target_version, input.package_sha256),
        revision,
    ) || (input.action == "disable"
        && previous != Some((input.target_version, input.package_sha256)))
    {
        return Err(conflict());
    }
    Ok(report)
}

pub(crate) fn require_migration_receipt(
    tx: &Transaction<'_>,
    command: PluginStateMigration<'_>,
    revision: u64,
) -> StorageResult<()> {
    // 迁移记录与成功回执原子提交。长期启动不依赖有独立保留期的审计事件。
    let response: String = tx
        .query_row(
            "SELECT receipt_json FROM plugin_admin_intents
         WHERE command_digest=?1 AND action='upgrade' AND plugin_id=?2
           AND target_version=?3 AND package_sha256=?4 AND expected_revision=?5
           AND resulting_revision=?6 AND rejection_code IS NULL
           AND length(CAST(receipt_json AS BLOB))<=?7",
            params![
                command.command_digest,
                command.target.plugin_id,
                command.target.plugin_version,
                command.target.package_sha256,
                command.expected_revision.to_string(),
                revision.to_string(),
                MAX_RECEIPT_BYTES
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(conflict)?;
    let receipt: Receipt = serde_json::from_str(&response).map_err(|_| conflict())?;
    if !receipt.matches_selection(
        "upgrade",
        command.target.plugin_id,
        (command.target.plugin_version, command.target.package_sha256),
        revision,
    ) || receipt.checked_previous()?
        != Some((command.source.plugin_version, command.source.package_sha256))
    {
        return Err(conflict());
    }
    Ok(())
}

pub(crate) fn require_retained_receipt(
    tx: &Transaction<'_>,
    command_digest: &str,
    pin: PluginStatePin<'_>,
    revision: u64,
    active: bool,
    published: Option<PluginAdminSelection<'_>>,
) -> StorageResult<()> {
    let action = if active { "rollback" } else { "disable" };
    let expected = revision.checked_sub(1).ok_or_else(conflict)?;
    let response: String = tx
        .query_row(
            "SELECT receipt_json FROM plugin_admin_intents
         WHERE command_digest=?1 AND action=?2 AND plugin_id=?3
           AND target_version=?4 AND package_sha256=?5 AND expected_revision=?6
           AND resulting_revision=?7 AND rejection_code IS NULL
           AND length(CAST(receipt_json AS BLOB))<=?8",
            params![
                command_digest,
                action,
                pin.plugin_id,
                pin.plugin_version,
                pin.package_sha256,
                expected.to_string(),
                revision.to_string(),
                MAX_RECEIPT_BYTES
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(conflict)?;
    let receipt: Receipt = serde_json::from_str(&response).map_err(|_| conflict())?;
    let target = (pin.plugin_version, pin.package_sha256);
    let previous = receipt.checked_previous()?;
    if !receipt.matches_selection(action, pin.plugin_id, target, revision)
        || (!active && previous != Some(target))
        || published.is_some_and(|selection| selection.previous != previous)
    {
        return Err(conflict());
    }
    Ok(())
}

pub(super) fn valid_rejection(code: &str) -> bool {
    matches!(code, "not_found" | "conflict" | "denied" | "unavailable")
}
