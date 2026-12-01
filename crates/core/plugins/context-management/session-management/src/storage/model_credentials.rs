//! 业务库记录模型凭据选版、审计及轮换回执，密钥只在系统凭据库。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

pub struct ModelCredentialRotation<'a> {
    pub scope: &'a str,
    pub version: &'a str,
    pub previous: Option<&'a str>,
    pub request_key: &'a str,
    pub confirmation_hash: &'a str,
    pub actor: &'a str,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CredentialPin {
    model_scope: String,
    #[serde(deserialize_with = "Option::deserialize")]
    model_version: Option<String>,
}

impl SqliteStore {
    pub fn active_model_credential(&self, scope: &str) -> StorageResult<Option<String>> {
        self.with_read_connection(|db| active(db, scope))
    }

    /// 禁止静态凭据绕过已经接纳的版本化（含无凭据选版）Turn。
    pub fn has_unfinished_model_credential_pins(&self) -> StorageResult<bool> {
        self.with_read_connection(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM turns
                   WHERE state NOT IN ('Completed','Failed','Cancelled')
                     AND CASE WHEN json_valid(secret_reference_versions_json)
                       THEN json_type(secret_reference_versions_json) != 'object'
                         OR json_type(secret_reference_versions_json,'$.model_scope') IS NOT NULL
                         OR json_type(secret_reference_versions_json,'$.model_version') IS NOT NULL
                       ELSE 1 END)",
                [],
                |row| row.get(0),
            )?)
        })
    }

    pub fn model_credential_receipt(
        &self,
        scope: &str,
        request_key: &str,
        confirmation_hash: &str,
        actor: &str,
    ) -> StorageResult<Option<String>> {
        self.with_read_connection(|db| {
            lookup(db, scope, request_key, confirmation_hash, actor)
                .map(|receipt| receipt.filter(|row| row.published).map(|row| row.version))
        })
    }

    /// 先登记版本，崩溃时可以定位尚未发布的系统凭据。
    pub fn stage_model_credential(
        &self,
        rotation: &ModelCredentialRotation<'_>,
    ) -> StorageResult<()> {
        rotation.validate()?;
        self.with_durable_transaction(|tx| {
            if let Some(row) = rotation.lookup(tx)? {
                return if row.version == rotation.version && row.state == "staged" {
                    Ok(())
                } else {
                    Err(conflict())
                };
            }
            rotation.check_expected(tx)?;
            tx.execute(
                "INSERT INTO model_credential_versions(
                     version,scope,state,previous_version,request_key,confirmation_hash,actor
                 ) VALUES(?1,?2,'staged',?3,?4,?5,?6)",
                params![
                    rotation.version,
                    rotation.scope,
                    rotation.previous,
                    rotation.request_key,
                    rotation.confirmation_hash,
                    rotation.actor
                ],
            )?;
            Ok(())
        })
    }

    /// 键值经验证后执行比较交换，选版、幂等回执和审计一并提交。
    pub fn publish_model_credential(
        &self,
        rotation: &ModelCredentialRotation<'_>,
    ) -> StorageResult<()> {
        rotation.validate()?;
        self.with_durable_transaction(|tx| {
            let staged = rotation.lookup(tx)?.ok_or_else(conflict)?;
            if staged.version != rotation.version || staged.state != "staged" {
                return Err(conflict());
            }
            rotation.check_expected(tx)?;
            if let Some(previous) = rotation.previous {
                require_one(tx.execute(
                    "UPDATE model_credential_versions SET state='retained'
                     WHERE version=?1 AND scope=?2 AND state='active'",
                    params![previous, rotation.scope],
                )?)?;
            }
            require_one(tx.execute(
                "UPDATE model_credential_versions
                 SET state='active', published_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE version=?1 AND scope=?2 AND state='staged' AND previous_version IS ?3",
                params![rotation.version, rotation.scope, rotation.previous],
            )?)?;
            tx.execute(
                "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,
                                            action,resource,decision,details_digest,retention_until)
                 SELECT 'model-credential:' || version,published_at,request_key,request_key,actor,
                        'model_credential.rotate',scope,'applied',confirmation_hash,
                        strftime('%Y-%m-%dT%H:%M:%fZ',published_at,'+90 days')
                 FROM model_credential_versions WHERE version=?1",
                [rotation.version],
            )?;
            Ok(())
        })
    }

    pub fn turn_model_credential(&self, turn: &str, scope: &str) -> StorageResult<Option<String>> {
        self.with_read_transaction(|tx| {
            let Some(pin) = assignment(tx, turn)? else {
                return Ok(None);
            };
            if pin.model_scope != scope {
                return Err(conflict());
            }
            if let Some(version) = &pin.model_version {
                let available: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM model_credential_versions
                       WHERE scope=?1 AND version=?2 AND state IN ('active','retained'))",
                    params![scope, version],
                    |row| row.get(0),
                )?;
                if !available {
                    return Err(conflict());
                }
            }
            Ok(pin.model_version)
        })
    }

    /// 已固定到回环模型的 Turn 不得转交未装配该凭据作用域的 Provider。
    pub fn verify_turn_model_credential_scope(
        &self,
        turn: &str,
        scope: Option<&str>,
    ) -> StorageResult<()> {
        self.with_read_connection(|db| {
            if assignment(db, turn)?.is_none_or(|pin| scope == Some(pin.model_scope.as_str())) {
                Ok(())
            } else {
                Err(conflict())
            }
        })
    }

    /// 只领取不可能再由现有 Turn 执行的旧版本，系统删除失败可安全重试。
    pub fn claim_retired_model_credentials(&self) -> StorageResult<Vec<String>> {
        self.with_durable_transaction(|tx| {
            let mut statement = tx.prepare(
                "UPDATE model_credential_versions SET state='deleting'
                 WHERE version IN (
                   SELECT version FROM model_credential_versions c WHERE (
                     state='deleting' OR
                     (state='staged' AND staged_at < datetime('now','-5 minutes')) OR
                     (state='retained' AND NOT EXISTS(
                       SELECT 1 FROM turns t WHERE state NOT IN ('Completed','Failed','Cancelled')
                         AND CASE WHEN json_valid(t.secret_reference_versions_json)
                           THEN json_extract(t.secret_reference_versions_json,'$.model_version')=c.version
                           ELSE 1 END
                     ))
                   ) ORDER BY version LIMIT 4
                 ) RETURNING version",
            )?;
            Ok(statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
    }

    pub fn finish_model_credential_retirement(&self, version: &str) -> StorageResult<()> {
        self.with_durable_transaction(|tx| {
            tx.execute(
                "DELETE FROM model_credential_versions
                 WHERE version=?1 AND state='deleting' AND published_at IS NULL",
                [version],
            )?;
            tx.execute(
                "UPDATE model_credential_versions SET state='deleted'
                 WHERE version=?1 AND state='deleting'",
                [version],
            )?;
            Ok(())
        })
    }
}

fn assignment(db: &Connection, turn: &str) -> StorageResult<Option<CredentialPin>> {
    let raw: String = db
        .query_row(
            "SELECT secret_reference_versions_json FROM turns WHERE turn_id=?1",
            [turn],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound("Turn".into()))?;
    let fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&raw).map_err(|_| conflict())?;
    if !fields.contains_key("model_scope") && !fields.contains_key("model_version") {
        return Ok(None);
    }
    serde_json::from_value(serde_json::Value::Object(fields))
        .map(Some)
        .map_err(|_| conflict())
}

pub(super) fn active_assignment(db: &Transaction<'_>, scope: &str) -> StorageResult<String> {
    let pin = CredentialPin {
        model_scope: scope.to_owned(),
        model_version: active(db, scope)?,
    };
    serde_json::to_string(&pin).map_err(|_| conflict())
}

fn active(db: &Connection, scope: &str) -> StorageResult<Option<String>> {
    if !digest(scope, 64) {
        return Err(conflict());
    }
    Ok(db
        .query_row(
            "SELECT version FROM model_credential_versions WHERE scope=?1 AND state='active'",
            [scope],
            |row| row.get(0),
        )
        .optional()?)
}

struct RotationRow {
    version: String,
    state: String,
    published: bool,
}

fn lookup(
    db: &Connection,
    scope: &str,
    request: &str,
    confirmation: &str,
    actor: &str,
) -> StorageResult<Option<RotationRow>> {
    db.query_row(
        "SELECT version,state,published_at IS NOT NULL,confirmation_hash=?3 AND actor=?4
         FROM model_credential_versions WHERE scope=?1 AND request_key=?2",
        params![scope, request, confirmation, actor],
        |row| {
            Ok((
                RotationRow {
                    version: row.get(0)?,
                    state: row.get(1)?,
                    published: row.get(2)?,
                },
                row.get::<_, bool>(3)?,
            ))
        },
    )
    .optional()?
    .map(|(row, matches)| if matches { Ok(row) } else { Err(conflict()) })
    .transpose()
}

impl ModelCredentialRotation<'_> {
    fn validate(&self) -> StorageResult<()> {
        if digest(self.version, 32)
            && self.previous.is_none_or(|value| digest(value, 32))
            && digest(self.scope, 64)
            && digest(self.request_key, 64)
            && digest(self.confirmation_hash, 64)
            && !self.actor.is_empty()
            && self.actor.len() <= 256
            && self.actor.bytes().all(|byte| byte.is_ascii_graphic())
        {
            Ok(())
        } else {
            Err(conflict())
        }
    }

    fn lookup(&self, db: &Connection) -> StorageResult<Option<RotationRow>> {
        lookup(
            db,
            self.scope,
            self.request_key,
            self.confirmation_hash,
            self.actor,
        )
    }

    fn check_expected(&self, db: &Connection) -> StorageResult<()> {
        if active(db, self.scope)?.as_deref() == self.previous {
            Ok(())
        } else {
            Err(conflict())
        }
    }
}

fn digest(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn require_one(changed: usize) -> StorageResult<()> {
    if changed == 1 {
        Ok(())
    } else {
        Err(conflict())
    }
}

fn conflict() -> StorageError {
    StorageError::Conflict("model credential version conflict".into())
}
