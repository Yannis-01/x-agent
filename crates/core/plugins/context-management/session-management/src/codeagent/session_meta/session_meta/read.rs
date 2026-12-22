//! session-meta 的读取与重建：reconcile、按事件顺序投影、CAS 安装。
//!
//! 方法为 `pub(super)`，只由 [`super::SessionMeta`] 门面与写入管线调用。

use super::*;

impl SessionMeta {
    /// 统一 reconcile：命中直接复用；落后补 replay；失效完整重建。失败不覆盖旧 cache。
    ///
    /// 调用方可以是读取，也可以是写入前的对齐；整个过程持有会话写锁，因此不会和同一个会话的
    /// 提交后的投影更新交错。
    pub(super) async fn reconcile_with(
        &self,
        session_id: &SessionId,
        install: InstallMode<'_>,
    ) -> Result<Reconciled, MetaError> {
        let lock = self.session_lock(session_id);
        let _guard = lock.lock().await;
        self.reconcile_locked(session_id, false, install).await
    }

    /// reconcile 的实现；**调用方必须已持有该会话写锁**。
    ///
    /// `force_read` 为真时即使 cache 已 `ready` 也补一次尾部 replay（用于提交后发现空洞）。
    pub(super) async fn reconcile_locked(
        &self,
        session_id: &SessionId,
        force_read: bool,
        install: InstallMode<'_>,
    ) -> Result<Reconciled, MetaError> {
        let existing = self.cached_entry(session_id);
        if let Some(hit) = Self::ready_hit(&existing, force_read) {
            return Ok(hit);
        }
        let (mut values, mut checkpoint, from, rebuilt) =
            self.load_base(session_id, &existing).await;
        if from == 1 {
            values.clear();
            checkpoint = MetaCheckpoint::default();
        }
        let (values, checkpoint) = self
            .replay_records(session_id, values, checkpoint, from)
            .await?;
        // 离线写入：未登记的会话没有代次可核对，只把行写回表，不在内存里驻留投影。
        if let InstallMode::Detached = install {
            return Ok(self
                .persist_detached(session_id, values, checkpoint, rebuilt, from)
                .await);
        }
        // 只有拿到（或已经持有）当前代次许可时才安装：读路径在关闭/未登记会话上只读，
        // 既不驻留内存投影，也不把行写回表（归档删除之后不会被一次读复活）。
        // 读路径自行取得的许可要一直持有到安装 + 落表结束：提前释放会让关闭清理插到中间，
        // 清完缓存后又被本次安装写回来。
        let acquired = match install {
            InstallMode::Permit(_) => None,
            InstallMode::TryAcquire => self.inner.gate.try_permit(session_id),
            // 已在上方返回。
            InstallMode::Detached => None,
        };
        let may_install = match install {
            InstallMode::Permit(permit) => {
                self.inner.gate.generation(session_id) == Some(permit.generation())
            }
            InstallMode::TryAcquire => acquired.as_ref().is_some_and(|permit| {
                self.inner.gate.generation(session_id) == Some(permit.generation())
            }),
            InstallMode::Detached => false,
        };
        if !may_install {
            return Ok(Reconciled {
                values,
                checkpoint,
                rebuilt,
                stale: false,
            });
        }
        self.install_and_persist(session_id, &existing, values, checkpoint, rebuilt, from)
            .await
    }

    /// 离线写入的落表：把补 replay 得到的整份快照写成 projection-cache，不写内存投影。
    async fn persist_detached(
        &self,
        session_id: &SessionId,
        values: MetaSnapshot,
        checkpoint: MetaCheckpoint,
        rebuilt: bool,
        from: Revision,
    ) -> Reconciled {
        let stale = self.persist_rows(session_id, &values, checkpoint).await;
        Reconciled {
            values,
            checkpoint,
            rebuilt: rebuilt || from == 1,
            stale,
        }
    }

    /// 取重建基线：命中内存投影则从它的水位之后补 replay；否则用行集或持久化水位做起点。
    async fn load_base(
        &self,
        session_id: &SessionId,
        existing: &Option<CacheEntry>,
    ) -> (MetaSnapshot, MetaCheckpoint, Revision, bool) {
        if let Some(entry) = existing.as_ref()
            && entry.checkpoint.projection_version == META_PROJECTION_VERSION
        {
            return (
                entry.values.clone(),
                entry.checkpoint,
                entry.checkpoint.transcript_revision.saturating_add(1),
                false,
            );
        }
        let rows = run_blocking_positional({
            let store = Arc::clone(&self.inner.store);
            let session = session_id.clone();
            move || store.load(&session)
        })
        .await;
        match rows {
            Ok(rows) if rows_are_trusted(&rows) => baseline_from_rows(rows),
            Ok(rows) if rows.is_empty() => {
                // 空投影在行里没有修订可读，水位单独持久化：投影被清空到 N+1 后重建从
                // N+1 之后继续，不会重放整段事件，也不会把旧快照当成"没写过"。
                let stored = self.persisted_checkpoint(session_id).await.unwrap_or(0);
                (
                    MetaSnapshot::new(),
                    MetaCheckpoint {
                        transcript_revision: stored,
                        metadata_projection_revision: 0,
                        projection_version: META_PROJECTION_VERSION,
                    },
                    stored.saturating_add(1),
                    stored == 0,
                )
            }
            Err(_) => {
                // 投影表读失败会被当成"没有基线"，回退成从修订 1 全量重放。这里在会话写锁内，
                // 只记已算好的稳定分类，不格式化错误。
                agent_telemetry::event!(
                    Warn,
                    "session_meta_projection_baseline_read_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = "read_failed",
                    "session_meta_projection_baseline_read_failed"
                );
                (MetaSnapshot::new(), MetaCheckpoint::default(), 1, true)
            }
            _ => (MetaSnapshot::new(), MetaCheckpoint::default(), 1, true),
        }
    }

    /// 从 `from` 起按事件顺序补 replay，逐条把变更叠加进 values。
    async fn replay_records(
        &self,
        session_id: &SessionId,
        mut values: MetaSnapshot,
        mut checkpoint: MetaCheckpoint,
        from: Revision,
    ) -> Result<(MetaSnapshot, MetaCheckpoint), MetaError> {
        let records = self.read_metadata_records(session_id, from).await?;
        for record in &records {
            for change in project_record(record) {
                checkpoint.transcript_revision = checkpoint
                    .transcript_revision
                    .max(change.transcript_revision);
                checkpoint.metadata_projection_revision = change
                    .embedded_projection_revision
                    .filter(|embedded| *embedded > checkpoint.metadata_projection_revision)
                    .unwrap_or_else(|| checkpoint.metadata_projection_revision + 1);
                checkpoint.projection_version = META_PROJECTION_VERSION;
                match change.value {
                    Some(value) => {
                        values.insert(change.key, value);
                    }
                    None => {
                        values.remove(&change.key);
                    }
                }
            }
        }
        Ok((
            values,
            MetaCheckpoint {
                projection_version: META_PROJECTION_VERSION,
                ..checkpoint
            },
        ))
    }

    /// CAS 安装 reconcile 结果并落表；写锁内安装失败时以当前 cache 为准。
    async fn install_and_persist(
        &self,
        session_id: &SessionId,
        existing: &Option<CacheEntry>,
        values: MetaSnapshot,
        checkpoint: MetaCheckpoint,
        rebuilt: bool,
        from: Revision,
    ) -> Result<Reconciled, MetaError> {
        let expected = existing.as_ref().map(|entry| entry.checkpoint);
        let installed = self.install_entry(
            session_id,
            expected,
            CacheEntry {
                values: values.clone(),
                checkpoint,
                ready: true,
                stale: false,
            },
        );
        if !installed {
            // 写锁内不应发生；保守地以当前 cache 为准，绝不覆盖更新的投影。
            return match self.cached_entry(session_id) {
                Some(entry) if entry.ready => Ok(Reconciled {
                    values: entry.values,
                    checkpoint: entry.checkpoint,
                    rebuilt: false,
                    stale: entry.stale,
                }),
                _ => Err(persist_error(
                    "",
                    "session-meta projection cache contended".to_string(),
                )),
            };
        }
        let stale = self.persist_rows(session_id, &values, checkpoint).await;
        Ok(Reconciled {
            values,
            checkpoint,
            rebuilt: rebuilt || from == 1,
            stale,
        })
    }

    fn ready_hit(existing: &Option<CacheEntry>, force_read: bool) -> Option<Reconciled> {
        let entry = existing.as_ref()?;
        if force_read || !entry.ready || entry.stale {
            return None;
        }
        if entry.checkpoint.projection_version != META_PROJECTION_VERSION {
            return None;
        }
        Some(Reconciled {
            values: entry.values.clone(),
            checkpoint: entry.checkpoint,
            rebuilt: false,
            stale: false,
        })
    }

    /// CAS 安装 reconcile 结果：当前 checkpoint 与读取时一致才覆盖。
    pub(super) fn install_entry(
        &self,
        session_id: &SessionId,
        expected: Option<MetaCheckpoint>,
        entry: CacheEntry,
    ) -> bool {
        let Ok(mut cache) = self.inner.cache.write() else {
            return false;
        };
        match cache.get(session_id) {
            None if expected.is_none() => {
                cache.insert(session_id.clone(), entry);
                true
            }
            Some(current) if Some(current.checkpoint) == expected => {
                cache.insert(session_id.clone(), entry);
                true
            }
            _ => false,
        }
    }

    /// 从 `from` 起读取元数据相关条目；读取失败返回 `Persist` 且不改动旧 cache。
    pub(super) async fn read_metadata_records(
        &self,
        session_id: &SessionId,
        from: Revision,
    ) -> Result<Vec<EntryRecord>, MetaError> {
        let target = TranscriptTarget::Session(session_id.clone());
        let params = ReadParams {
            select: Some(METADATA_ENTRY_TYPES.to_vec()),
            range: ReadRange {
                from,
                to: None,
                limit: None,
            },
            ..ReadParams::default()
        };
        self.inner
            .transcript
            .api
            .read_events(&target, &params)
            .await
            .map_err(|error| MetaError::Persist {
                name: String::new(),
                reason: format!("read metadata events failed: {error:?}"),
            })
    }

    /// 批量读取列表场景的 projection-cache：只有水位已覆盖扫描到的 transcript 尾部、
    /// 且行版本可信的会话才返回快照；其余由调用方回退完整 reconcile。
    pub(super) async fn cached_batch(
        &self,
        sessions: &[(SessionId, Revision)],
    ) -> Result<HashMap<SessionId, MetaSnapshot>, MetaError> {
        if sessions.is_empty() {
            return Ok(HashMap::new());
        }
        let store = Arc::clone(&self.inner.store);
        let ids: Vec<SessionId> = sessions
            .iter()
            .map(|(session_id, _)| session_id.clone())
            .collect();
        let loaded = run_blocking_positional(move || store.load_cached_batch(&ids))
            .await
            .map_err(|reason| persist_error("session_meta_batch", reason))?;
        let mut by_id: HashMap<SessionId, (Vec<MetaRow>, Option<u64>)> = loaded
            .into_iter()
            .map(|(session_id, rows, watermark)| (session_id, (rows, watermark)))
            .collect();
        let mut out = HashMap::new();
        for (session_id, expected) in sessions {
            let Some((rows, watermark)) = by_id.remove(session_id) else {
                continue;
            };
            if watermark.unwrap_or(0) < *expected {
                continue;
            }
            if rows.is_empty() {
                out.insert(session_id.clone(), MetaSnapshot::new());
                continue;
            }
            if !rows_are_trusted(&rows) {
                continue;
            }
            let values = rows
                .into_iter()
                .map(|row| ((row.plugin_name, row.name), row.value))
                .collect();
            out.insert(session_id.clone(), values);
        }
        Ok(out)
    }

    /// 从存储读取一个会话持久化的投影水位；空投影也有水位，读取失败时视为未知（`None`）。
    pub(super) async fn persisted_checkpoint(&self, session_id: &SessionId) -> Option<u64> {
        let stored = run_blocking_positional({
            let store = Arc::clone(&self.inner.store);
            let session = session_id.clone();
            move || store.checkpoint(&session)
        })
        .await;
        match stored {
            Ok(checkpoint) => checkpoint,
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_projection_baseline_read_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = "checkpoint_unavailable",
                    "session_meta_projection_baseline_read_failed"
                );
                None
            }
        }
    }
}

/// 由可信行集还原投影基线。
fn baseline_from_rows(rows: Vec<MetaRow>) -> (MetaSnapshot, MetaCheckpoint, Revision, bool) {
    let from = rows
        .iter()
        .map(|row| row.transcript_revision)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let checkpoint = MetaCheckpoint {
        transcript_revision: from - 1,
        metadata_projection_revision: rows
            .iter()
            .map(|row| row.metadata_projection_revision)
            .max()
            .unwrap_or(0),
        projection_version: META_PROJECTION_VERSION,
    };
    let values = rows
        .into_iter()
        .map(|row| ((row.plugin_name, row.name), row.value))
        .collect();
    (values, checkpoint, from, false)
}
