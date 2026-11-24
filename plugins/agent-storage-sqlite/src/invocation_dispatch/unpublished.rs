//! 只有受信任驱动确认从未进入发布操作时才关闭意图。

use super::*;

const NOT_PUBLISHED: &str = "NotPublished";

impl SqliteStore {
    /// 查询精确匹配且已关闭的未发布意图，重复批准不能重新执行它。
    pub fn external_invocation_not_published(
        &self,
        intent: ExternalInvocationIntent<'_>,
    ) -> StorageResult<bool> {
        self.external_invocation_not_published_with(intent, None)
    }

    pub fn targeted_external_invocation_not_published(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: ExternalInvocationTarget<'_>,
    ) -> StorageResult<bool> {
        self.external_invocation_not_published_with(intent, Some(target))
    }

    fn external_invocation_not_published_with(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> StorageResult<bool> {
        validate_intent(&intent)?;
        self.with_read_transaction(|transaction| {
            Ok(read_existing(transaction, &intent, target)?
                .is_some_and(|row| row.phase == "Failed" && row.side_effect_state == NOT_PUBLISHED))
        })
    }

    /// 失败事实、意图关闭、释放占位同时提交。失败后保留原调用供对账。
    pub fn record_unpublished_invocation(
        &self,
        intent: ExternalInvocationIntent<'_>,
    ) -> StorageResult<()> {
        self.record_unpublished_with(intent, None)
    }

    /// 启动后的对账即使找不到文件也不会调用此入口。仅可信宿主可确认本次尚未发布。
    pub fn record_targeted_unpublished_invocation(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: ExternalInvocationTarget<'_>,
    ) -> StorageResult<()> {
        self.record_unpublished_with(intent, Some(target))
    }

    fn record_unpublished_with(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> StorageResult<()> {
        validate_intent(&intent)?;
        self.with_durable_transaction(|transaction| {
            let Some(row) = read_existing(transaction, &intent, target)? else {
                return Err(StorageError::TurnConflict);
            };
            if row.phase == "Failed" && row.side_effect_state == NOT_PUBLISHED {
                return Ok(());
            }
            if row.phase != "Started" || row.side_effect_state != "IntentRecorded" {
                return Err(StorageError::TurnConflict);
            }
            if transaction.execute(
                "UPDATE turns SET active_invocation_id = NULL
                 WHERE turn_id = ?1 AND session_id = ?2 AND state = 'Running'
                   AND state_version = ?3 AND active_invocation_id = ?4",
                params![
                    intent.turn_id,
                    intent.session_id,
                    intent.turn_state_version,
                    intent.invocation_id
                ],
            )? != 1
            {
                return Err(StorageError::TurnConflict);
            }
            let now = timestamp(transaction)?;
            transaction.execute(
                "UPDATE invocations SET phase = 'Failed', side_effect_state = ?2, completed_at = ?3
                 WHERE invocation_id = ?1",
                params![intent.invocation_id, NOT_PUBLISHED, now],
            )?;
            append_fact(transaction, &intent, "InvocationNotPublished", &now)
        })
    }
}

/// 核对派发和关闭时写入的同一份事实，供删除事务判断是否需要清理文件。
pub(crate) fn has_unpublished_invocation_evidence(
    tx: &Transaction<'_>,
    invocation_id: &str,
    session_id: &str,
) -> StorageResult<bool> {
    let fact: Option<(String, String)> = tx
        .query_row(
            "SELECT terminal.payload_json, terminal.payload_digest
             FROM invocations i JOIN turns t USING(turn_id)
             JOIN events started ON started.event_id = ?3 AND started.turn_id = i.turn_id
                 AND started.session_id = t.session_id AND started.event_type = 'InvocationStarted'
                 AND started.event_version = 1 AND started.occurred_at = i.started_at
             JOIN events terminal ON terminal.event_id = ?4 AND terminal.turn_id = i.turn_id
                 AND terminal.session_id = t.session_id AND terminal.event_type = 'InvocationNotPublished'
                 AND terminal.event_version = 1 AND terminal.occurred_at = i.completed_at
             WHERE i.invocation_id = ?1 AND t.session_id = ?2 AND i.kind IN ('Tool', 'Executor')
                 AND i.phase = 'Failed' AND i.side_effect_state = ?5 AND i.result_reference IS NULL
                 AND started.sequence < terminal.sequence
                 AND started.payload_reference IS NULL AND terminal.payload_reference IS NULL
                 AND started.payload_json = terminal.payload_json
                 AND started.payload_digest = terminal.payload_digest
                 AND NOT EXISTS (SELECT 1 FROM events WHERE event_id IN (?6, ?7))",
            params![
                invocation_id,
                session_id,
                event_id(invocation_id, "InvocationStarted"),
                event_id(invocation_id, "InvocationNotPublished"),
                NOT_PUBLISHED,
                event_id(invocation_id, "InvocationCompleted"),
                event_id(invocation_id, "InvocationReconciled"),
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((payload, payload_digest)) = fact else {
        return Ok(false);
    };
    // 两份正文相等只是第一步，还需复算摘要并核对正文指向的调用。
    let decoded = serde_json::from_str::<serde_json::Value>(&payload).ok();
    Ok(digest(&payload) == payload_digest
        && decoded.is_some_and(|fact| {
            fact["invocation_id"].as_str() == Some(invocation_id)
                && fact["turn_state_version"].as_u64().is_some()
                && fact["budget_digest"].as_str().is_some_and(|value| {
                    value.len() == 64
                        && value
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                })
        }))
}
