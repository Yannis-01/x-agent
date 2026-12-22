//! session-meta 的写入管线：许可、事实追加、按修订顺序叠加投影、落表。
//!
//! 方法为 `pub(super)`，只由 [`super::SessionMeta`] 门面与本模块内的提交链调用。

use super::*;
use context_management_contracts::transcript::transcript::AppendReceipt;

/// 一次写入在 pre hook 之后的结论：旧值、最终值、本次估算的辅助水位。
struct Admitted {
    old_value: Option<MetaValue>,
    final_value: Option<MetaValue>,
    projection_revision: u64,
}

/// 已耐久提交的元数据事实及其对应的投影 checkpoint。
struct Fact {
    changed: MetaChangedEntry,
    checkpoint: MetaCheckpoint,
    receipt: AppendReceipt,
}

/// 一次写入的准入结论。
enum Admission {
    /// 会话在本进程有活跃登记：持有本代次的许可，关闭流程会等它归还。
    Registered(Permit),
    /// 会话未在本进程打开（重启后尚未加载，或已经关闭）：离线写入不经门闩。
    Detached,
}

impl Admission {
    /// 写入前对齐投影时的安装方式。
    fn install(&self) -> InstallMode<'_> {
        match self {
            Self::Registered(permit) => InstallMode::Permit(permit),
            // 未登记的会话拿不到许可：只读对齐，不驻留内存投影。
            Self::Detached => InstallMode::TryAcquire,
        }
    }
}

fn receipt_of(
    session_id: SessionId,
    transcript_revision: Revision,
    metadata_projection_revision: u64,
    changed_entries: Vec<MetaChangedEntry>,
    effective_snapshot: MetaSnapshot,
) -> MetaReceipt {
    MetaReceipt {
        session_id,
        transcript_revision,
        metadata_projection_revision,
        projection_version: META_PROJECTION_VERSION,
        changed_entries,
        effective_snapshot,
    }
}

impl SessionMeta {
    /// 统一的提交链路：取许可 → 校验与 pre hook → 追加事实 → 按修订叠加投影 → 通知。
    ///
    /// `detached` 为真时会话未在本进程登记也继续（离线写入），否则这类写入返回 `NotActive`。
    #[allow(
        clippy::too_many_arguments,
        reason = "写入链路的显式参数比包装结构更直观"
    )]
    pub(super) async fn commit(
        &self,
        session_id: SessionId,
        plugin_name: String,
        name: String,
        value: Option<MetaValue>,
        event_source: MetadataEventSource,
        hook_source: MetaChangeSource,
        operation_id: Option<OperationId>,
        expected_revision: Option<Revision>,
        expected_metadata_projection_revision: Option<u64>,
        detached: bool,
    ) -> Result<MetaReceipt, MetaError> {
        let admission = self.admission(&session_id, detached).await?;
        let admitted = self
            .admit(
                &session_id,
                &plugin_name,
                &name,
                value,
                hook_source,
                expected_metadata_projection_revision,
                admission.install(),
            )
            .await?;
        let fact = self
            .append_fact(
                &session_id,
                &plugin_name,
                &name,
                admitted.final_value.clone(),
                event_source,
                admitted.projection_revision,
                expected_metadata_projection_revision,
                operation_id,
                expected_revision,
            )
            .await?;
        self.publish(
            session_id,
            &plugin_name,
            &name,
            admitted,
            fact,
            hook_source,
            &admission,
        )
        .await
    }

    /// 写入的准入；拿不到准入时返回 `NotActive`（尚未追加任何事实）。
    ///
    /// 已登记且未在关闭的会话取得许可。已登记但正在关闭的会话一律拒绝：它的删除或关闭流程
    /// 正在排空在途写入，不能再接受新的写入。未登记的会话只有离线写入才继续，且必须先由
    /// 转录端口确认会话存在（见 [`Self::ensure_exists`]）。
    async fn admission(
        &self,
        session_id: &SessionId,
        detached: bool,
    ) -> Result<Admission, MetaError> {
        match self.inner.gate.try_permit(session_id) {
            Some(permit) => Ok(Admission::Registered(permit)),
            None if detached && !self.inner.gate.is_registered(session_id) => {
                self.ensure_exists(session_id).await?;
                Ok(Admission::Detached)
            }
            None => Err(MetaError::NotActive {
                session_id: session_id.as_str().to_owned(),
            }),
        }
    }

    /// 离线写入的存在性判定：会话没有在本进程登记时，必须能从转录端口确认它存在。
    ///
    /// 重启后尚未加载的会话、只存在于兼容插槽的历史会话都算存在（由转录端口完成导入）。既没
    /// 有登记也没有转录的 ID 不能写入：否则会给一个不存在的会话留下 `MetadataChanged` 事实与
    /// `session_meta_checkpoint` 行，而错误还会被报成持久化失败而不是「会话不可写」。
    ///
    /// 判定失败（转录后端故障）按持久化失败返回，不当作「会话不存在」。
    async fn ensure_exists(&self, session_id: &SessionId) -> Result<(), MetaError> {
        match self.inner.transcript.api.session_exists(session_id).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(MetaError::NotActive {
                session_id: session_id.as_str().to_owned(),
            }),
            Err(error) => Err(MetaError::Persist {
                name: "session_exists".to_owned(),
                reason: format!("{error:?}"),
            }),
        }
    }

    /// 对齐投影、校验预期水位并跑 `change.pre`，得到本次最终值。
    #[allow(
        clippy::too_many_arguments,
        reason = "参数与 hook / 事件字段一一对应，包装结构反而更绕"
    )]
    async fn admit(
        &self,
        session_id: &SessionId,
        plugin_name: &str,
        name: &str,
        value: Option<MetaValue>,
        hook_source: MetaChangeSource,
        expected_metadata_projection_revision: Option<u64>,
        install: InstallMode<'_>,
    ) -> Result<Admitted, MetaError> {
        let base = self.reconcile_with(session_id, install).await?;
        check_expected(&base, expected_metadata_projection_revision)?;
        let key = (plugin_name.to_owned(), name.to_owned());
        let old_value = base.values.get(&key).cloned();
        // 删除一个不存在的键时，hook 看到 null 占位值。
        let hook_value = value
            .clone()
            .or_else(|| old_value.clone())
            .unwrap_or(MetaValue::Null);
        let decision = self
            .inner
            .events
            .change_pre(MetaChangePayload {
                session_id: session_id.clone(),
                name: name.to_owned(),
                plugin_name: plugin_name.to_owned(),
                old_value: old_value.clone(),
                value: hook_value,
                source: hook_source,
            })
            .await;
        let final_value = resolve_final_value(decision, value, plugin_name, name)?;
        Ok(Admitted {
            old_value,
            final_value,
            projection_revision: base.checkpoint.metadata_projection_revision + 1,
        })
    }

    /// 追加 `MetadataChanged` 事实，并组装投影所需的变更与 checkpoint。
    #[allow(
        clippy::too_many_arguments,
        reason = "事实追加的参数与事件字段一一对应"
    )]
    async fn append_fact(
        &self,
        session_id: &SessionId,
        plugin_name: &str,
        name: &str,
        final_value: Option<MetaValue>,
        event_source: MetadataEventSource,
        projection_revision: u64,
        expected_metadata_projection_revision: Option<u64>,
        operation_id: Option<OperationId>,
        expected_revision: Option<Revision>,
    ) -> Result<Fact, MetaError> {
        let entry = MetadataChangedEntry {
            base: EntryBase {
                session_id: session_id.as_str().to_owned(),
            },
            plugin_name: plugin_name.to_owned(),
            name: name.to_owned(),
            value: final_value.clone(),
            deleted: final_value.is_none(),
            source: event_source,
            metadata_projection_revision: projection_revision,
            expected_metadata_projection_revision,
        };
        let receipt = self
            .inner
            .transcript
            .api
            .append_entry(
                session_id,
                EntryInput::MetadataChanged(entry),
                expected_revision,
                operation_id,
            )
            .await
            .map_err(|error| transcript_error(name, error))?;
        Ok(Fact {
            changed: MetaChangedEntry {
                plugin_name: plugin_name.to_owned(),
                name: name.to_owned(),
                value: final_value,
                source: event_source,
                transcript_revision: receipt.revision,
                metadata_projection_revision: projection_revision,
            },
            checkpoint: MetaCheckpoint {
                transcript_revision: receipt.revision,
                metadata_projection_revision: projection_revision,
                projection_version: META_PROJECTION_VERSION,
            },
            receipt,
        })
    }

    /// 刷新投影并按结果发通知；被更晚修订越过时只返回回执、不重复通知。
    #[allow(
        clippy::too_many_arguments,
        reason = "参数与 hook / 事件字段一一对应，包装结构反而更绕"
    )]
    async fn publish(
        &self,
        session_id: SessionId,
        plugin_name: &str,
        name: &str,
        admitted: Admitted,
        fact: Fact,
        hook_source: MetaChangeSource,
        admission: &Admission,
    ) -> Result<MetaReceipt, MetaError> {
        let key = (plugin_name.to_owned(), name.to_owned());
        let written = match admission {
            Admission::Registered(permit) => {
                self.commit_cache(
                    &session_id,
                    key,
                    admitted.final_value,
                    fact.checkpoint,
                    permit,
                )
                .await
            }
            Admission::Detached => self.commit_detached(&session_id, fact.checkpoint).await,
        };
        if written.stale {
            agent_telemetry::event!(
                Warn,
                "session_meta_projection_cache_stale",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_meta_projection_cache_stale"
            );
        }
        if !written.applied {
            // operation_id 重放，或并发中更晚的提交已经越过本次修订：事实已提交，但不再重复
            // 通知，属于正常流程，不记日志。订阅方按 transcript 修订读事实。
            return Ok(receipt_of(
                session_id,
                fact.receipt.revision,
                written.checkpoint.metadata_projection_revision,
                Vec::new(),
                written.values,
            ));
        }
        // 通知里的辅助水位取生效快照的值：并发补 replay 时它可能高于本次估算值。
        let effective_projection = written.checkpoint.metadata_projection_revision;
        let changed = fact.changed;
        self.notify_applied(
            &session_id,
            admitted.old_value,
            &changed,
            hook_source,
            fact.receipt.revision,
            effective_projection,
            &written.values,
        )
        .await;
        Ok(receipt_of(
            session_id,
            fact.receipt.revision,
            effective_projection,
            vec![changed],
            written.values,
        ))
    }

    /// 面向订阅方的一次生效通知：内部 `change.post` + 对外 `session/updated`。
    async fn notify_applied(
        &self,
        session_id: &SessionId,
        old_value: Option<MetaValue>,
        changed: &MetaChangedEntry,
        hook_source: MetaChangeSource,
        transcript_revision: Revision,
        metadata_projection_revision: u64,
        projection: &MetaSnapshot,
    ) {
        self.inner
            .events
            .change_post(
                session_id,
                MetaChangePayload {
                    session_id: session_id.clone(),
                    name: changed.name.clone(),
                    plugin_name: changed.plugin_name.clone(),
                    old_value,
                    value: changed.value.clone().unwrap_or(MetaValue::Null),
                    source: hook_source,
                },
            )
            .await;
        self.inner
            .events
            .updated(
                session_id,
                SessionMetaUpdatedPayload {
                    transcript_revision,
                    metadata_projection_revision,
                    projection_version: META_PROJECTION_VERSION,
                    changed_entries: vec![changed.clone()],
                    title: Self::display_title(projection),
                },
            )
            .await;
    }

    /// 会话的显示标题：按会话查询使用的回退链，从写后的元数据投影解析。
    ///
    /// 首条 prompt 也是标题插件写入的元数据项，所以这里不需要另外读取转录。
    fn display_title(projection: &MetaSnapshot) -> String {
        use crate::codeagent::session::queries::{META_FIRST_PROMPT, meta_text, resolve_title};
        use crate::codeagent::session_meta::flatten_by_name;

        let metas = flatten_by_name(projection.clone());
        let first_prompt = meta_text(&metas, META_FIRST_PROMPT);
        resolve_title(&metas, first_prompt)
    }

    /// 离线写入提交后的投影刷新：不驻留内存，只把按转录补 replay 得到的整份快照落表。
    ///
    /// 快照总是从转录重建，所以同一会话上并发的离线写入无论谁先落表，行都与转录一致；
    /// 本次修订已不是最新时不再重复通知。追加事实之后会话若在本进程被打开，交给普通路径的
    /// 缓存纪律（它按代次重建），这里不落表；转录里已经找不到本次修订（会话被删除）时同样不落表。
    async fn commit_detached(
        &self,
        session_id: &SessionId,
        checkpoint: MetaCheckpoint,
    ) -> CacheWrite {
        let written = {
            let lock = self.session_lock(session_id);
            let _guard = lock.lock().await;
            if self.inner.gate.is_registered(session_id) {
                self.read_only_write(session_id)
            } else {
                match self
                    .reconcile_locked(session_id, true, InstallMode::Detached)
                    .await
                {
                    Ok(fresh)
                        if fresh.checkpoint.transcript_revision
                            >= checkpoint.transcript_revision =>
                    {
                        CacheWrite {
                            values: fresh.values,
                            checkpoint: fresh.checkpoint,
                            stale: fresh.stale,
                            applied: fresh.checkpoint.transcript_revision
                                == checkpoint.transcript_revision,
                        }
                    }
                    Ok(_) => self.read_only_write(session_id),
                    Err(error) => {
                        agent_telemetry::event!(
                            Warn,
                            "session_meta_detached_projection_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::warn!(
                            target: LOG_TARGET,
                            session_id = session_id.as_str(),
                            "error.type" = crate::diagnostics::meta_error_type(&error),
                            "session_meta_detached_projection_failed"
                        );
                        self.read_only_write(session_id)
                    }
                }
            }
        };
        // 未登记的会话没有关闭流程来回收锁槽位：离线写入结束时自己回收。
        self.prune_session_locks();
        written
    }

    /// 提交后刷新内存投影与 projection-cache。
    ///
    /// 并发纪律（不依赖 `max()` 兜底）：
    /// - 整个"读当前水位 → 叠加 → 装进内存 → 落盘"在同一会话写锁内完成；
    /// - 只有 `transcript_revision == 当前水位 + 1` 时才把本次变更叠加进去，checkpoint 精确置为
    ///   本次修订；
    /// - 水位已**越过**本次修订（并发中较慢的那次提交，事件早已被更晚的 replay 应用过）时不写值，
    ///   直接返回当前快照，避免旧值配新 checkpoint；
    /// - 出现空洞（另一个提交已追加但还没更新投影）时先按事件顺序补 replay，再返回补课后的快照。
    pub(super) async fn commit_cache(
        &self,
        session_id: &SessionId,
        key: MetaKey,
        value: Option<MetaValue>,
        checkpoint: MetaCheckpoint,
        permit: &Permit,
    ) -> CacheWrite {
        let lock = self.session_lock(session_id);
        let _guard = lock.lock().await;
        if self.inner.gate.generation(session_id) != Some(permit.generation()) {
            // 会话已被关闭或重开（代次变了）：不写缓存也不落表，避免已清理的投影回生。
            // 事件本身已耐久提交（事实不受影响），订阅方以 transcript 修订读事实。
            // 先放掉锁守卫再记，不持锁做格式化。
            drop(_guard);
            agent_telemetry::event!(
                Debug,
                "session_meta_notification_skipped_after_generation_change",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                generation = permit.generation(),
                "error.type" = "generation_mismatch",
                "session_meta_notification_skipped_after_generation_change"
            );
            return self.read_only_write(session_id);
        }
        if let Some(bootstrapped) = self
            .bootstrap_if_unusable(session_id, checkpoint, permit)
            .await
        {
            return bootstrapped;
        }
        self.apply_in_order(session_id, key, value, checkpoint, permit)
            .await
    }

    /// 会话已被关闭/重开时只读当前快照，不写缓存也不落表。
    fn read_only_write(&self, session_id: &SessionId) -> CacheWrite {
        let (values, checkpoint, stale) = match self.cached_entry(session_id) {
            Some(entry) => (entry.values, entry.checkpoint, entry.stale),
            None => (MetaSnapshot::new(), MetaCheckpoint::default(), false),
        };
        CacheWrite {
            values,
            checkpoint,
            stale,
            applied: false,
        }
    }

    /// 投影缺失或版本不符时先补一次 reconcile；重建已覆盖本次修订就由它负责通知。
    async fn bootstrap_if_unusable(
        &self,
        session_id: &SessionId,
        checkpoint: MetaCheckpoint,
        permit: &Permit,
    ) -> Option<CacheWrite> {
        let usable = self.cached_entry(session_id).is_some_and(|entry| {
            entry.ready && entry.checkpoint.projection_version == META_PROJECTION_VERSION
        });
        if usable {
            return None;
        }
        match self
            .reconcile_locked(session_id, false, InstallMode::Permit(permit))
            .await
        {
            Ok(fresh) if fresh.checkpoint.transcript_revision >= checkpoint.transcript_revision => {
                let applied =
                    fresh.checkpoint.transcript_revision == checkpoint.transcript_revision;
                Some(CacheWrite {
                    values: fresh.values,
                    checkpoint: fresh.checkpoint,
                    stale: fresh.stale,
                    applied,
                })
            }
            Ok(_) => None,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_projection_bootstrap_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = crate::diagnostics::meta_error_type(&error),
                    "session_meta_projection_bootstrap_failed"
                );
                None
            }
        }
    }

    /// 按 transcript 修订顺序叠加本次变更；空洞先补 replay，被更晚修订越过则只读返回。
    async fn apply_in_order(
        &self,
        session_id: &SessionId,
        key: MetaKey,
        value: Option<MetaValue>,
        checkpoint: MetaCheckpoint,
        permit: &Permit,
    ) -> CacheWrite {
        let (mut values, current, current_stale) = match self.cached_entry(session_id) {
            Some(entry) => (entry.values, entry.checkpoint, entry.stale),
            None => (MetaSnapshot::new(), MetaCheckpoint::default(), false),
        };
        if !self.cache_usable(session_id) {
            // 既没有可信起点又不能重建：不写入、也不声称追平，留给下一次读取补 replay。
            return CacheWrite {
                values,
                checkpoint: current,
                stale: true,
                applied: false,
            };
        }
        if checkpoint.transcript_revision <= current.transcript_revision {
            // 已被更晚的提交/重建覆盖：不写回旧值。
            return CacheWrite {
                values,
                checkpoint: current,
                stale: current_stale,
                applied: false,
            };
        }
        if checkpoint.transcript_revision > current.transcript_revision + 1 {
            return self
                .replay_gap(
                    session_id,
                    checkpoint,
                    permit,
                    values,
                    current,
                    current_stale,
                )
                .await;
        }
        match &value {
            Some(value) => {
                values.insert(key, value.clone());
            }
            None => {
                values.remove(&key);
            }
        }
        self.store_and_persist(session_id, values, checkpoint).await
    }

    /// 内存投影是否可用（本进程已校验过，且版本一致）。
    fn cache_usable(&self, session_id: &SessionId) -> bool {
        self.cached_entry(session_id).is_some_and(|entry| {
            entry.ready && entry.checkpoint.projection_version == META_PROJECTION_VERSION
        })
    }

    /// 有空洞时先按事件顺序补 replay，再判断本次修订是否仍是最新。
    async fn replay_gap(
        &self,
        session_id: &SessionId,
        checkpoint: MetaCheckpoint,
        permit: &Permit,
        values: MetaSnapshot,
        current: MetaCheckpoint,
        current_stale: bool,
    ) -> CacheWrite {
        match self
            .reconcile_locked(session_id, true, InstallMode::Permit(permit))
            .await
        {
            Ok(fresh) => {
                // 补 replay 已按顺序应用了本次事件；若它恰好是当前最新修订，由本次提交负责
                // 发通知；若已被更晚的提交越过，则交给那次提交（或已发过）。
                let applied =
                    fresh.checkpoint.transcript_revision == checkpoint.transcript_revision;
                CacheWrite {
                    applied,
                    values: fresh.values,
                    checkpoint: fresh.checkpoint,
                    stale: fresh.stale,
                }
            }
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_projection_gap_replay_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = crate::diagnostics::meta_error_type(&error),
                    "session_meta_projection_gap_replay_failed"
                );
                // 补放失败后旧快照不再可信；清掉 ready，下一次读取必须重新补放。
                if let Ok(mut cache) = self.inner.cache.write()
                    && let Some(entry) = cache.get_mut(session_id)
                {
                    entry.ready = false;
                    entry.stale = true;
                }
                // 不叠加：宁可让水位停在空洞前，由下一次读取补 replay，也不写出错位的投影。
                CacheWrite {
                    values,
                    checkpoint: current,
                    stale: current_stale,
                    applied: false,
                }
            }
        }
    }

    /// 安装本次叠加后的投影并落表。
    async fn store_and_persist(
        &self,
        session_id: &SessionId,
        values: MetaSnapshot,
        checkpoint: MetaCheckpoint,
    ) -> CacheWrite {
        match self.inner.cache.write() {
            Ok(mut cache) => {
                let entry = cache.entry(session_id.clone()).or_default();
                entry.values = values.clone();
                entry.checkpoint = checkpoint;
                entry.ready = true;
                entry.stale = false;
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_cache_poisoned",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "session_meta_cache_poisoned"
                );
            }
        }
        let stale = self.persist_rows(session_id, &values, checkpoint).await;
        CacheWrite {
            values,
            checkpoint,
            stale,
            applied: true,
        }
    }

    /// 把整份投影写成 projection-cache：失败只记 warn 并标记 stale，不回滚事实事件。
    ///
    /// 库内的写入自带水位校验（`replace_session` 在事务里比较已存修订），较旧的快照会被跳过，
    /// 不会被当成"已追平"写进去。
    pub(super) async fn persist_rows(
        &self,
        session_id: &SessionId,
        values: &MetaSnapshot,
        checkpoint: MetaCheckpoint,
    ) -> bool {
        let rows = self.rows_of(session_id, values, checkpoint);
        let failed = match run_blocking_positional({
            let store = Arc::clone(&self.inner.store);
            let session = session_id.clone();
            let revision = checkpoint.transcript_revision;
            move || store.replace_session(&session, &rows, revision)
        })
        .await
        {
            Ok(true) => false,
            Ok(false) => {
                // 库中已有更新的快照：本次较旧，保持库里的新值，不算失败。
                agent_telemetry::event!(
                    Debug,
                    "session_meta_projection_write_superseded",
                    session_id = session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "session_meta_projection_write_superseded"
                );
                false
            }
            Err(reason) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_projection_write_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason = reason.as_str(),
                    "session_meta_projection_write_failed"
                );
                true
            }
        };
        if let Ok(mut cache) = self.inner.cache.write()
            && let Some(entry) = cache.get_mut(session_id)
            && entry.checkpoint.transcript_revision == checkpoint.transcript_revision
        {
            // 只为这份快照更新 stale；更新的投影已经装进 cache 时不要覆盖它的状态。
            entry.stale = failed;
        }
        failed
    }

    pub(super) fn rows_of(
        &self,
        session_id: &SessionId,
        values: &MetaSnapshot,
        checkpoint: MetaCheckpoint,
    ) -> Vec<MetaRow> {
        let updated_at = (self.inner.clock)();
        let mut rows: Vec<MetaRow> = values
            .iter()
            .map(|((plugin_name, name), value)| MetaRow {
                session_id: session_id.clone(),
                plugin_name: plugin_name.clone(),
                name: name.clone(),
                value: value.clone(),
                transcript_revision: checkpoint.transcript_revision,
                metadata_projection_revision: checkpoint.metadata_projection_revision,
                projection_version: checkpoint.projection_version,
                updated_at,
            })
            .collect();
        rows.sort_by(|left, right| {
            left.plugin_name
                .cmp(&right.plugin_name)
                .then_with(|| left.name.cmp(&right.name))
        });
        rows
    }
}

/// 预期辅助水位不一致时拒绝；best-effort 校验，排序仍以 transcript 修订为准。
fn check_expected(base: &Reconciled, expected: Option<u64>) -> Result<(), MetaError> {
    match expected {
        Some(expected) if expected != base.checkpoint.metadata_projection_revision => {
            Err(MetaError::Stale {
                expected,
                actual: base.checkpoint.metadata_projection_revision,
            })
        }
        _ => Ok(()),
    }
}

/// pre hook 的结论落到最终值：Reject 直接失败；删除时 Modify 无意义。
fn resolve_final_value(
    decision: MetaChangeDecision,
    value: Option<MetaValue>,
    plugin_name: &str,
    name: &str,
) -> Result<Option<MetaValue>, MetaError> {
    match decision {
        MetaChangeDecision::Reject { reason } => Err(MetaError::Rejected {
            plugin_name: plugin_name.to_owned(),
            name: name.to_owned(),
            reason,
        }),
        MetaChangeDecision::Allow | MetaChangeDecision::Modify { .. } if value.is_none() => {
            Ok(None)
        }
        MetaChangeDecision::Allow => Ok(value),
        MetaChangeDecision::Modify { value } => Ok(Some(value)),
    }
}
