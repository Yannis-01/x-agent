//! `session-history` 的集成测试：内存登记不覆盖、范围查询边界、内存与各服务 `effects_in_range`
//! 的合并去重、按 `service_key` 分发回退（服务侧记录在进程内未登记也能回退、未知服务跳过、单条
//! 失败继续）、报告聚合、检查点分发与重复服务键覆盖。
//!
//! 持久化由各变更服务自负：本文件用 `FakeService` 模拟「服务侧已有持久化记录」，异步接口用
//! `futures_executor::block_on` 同步驱动。

use std::sync::{Arc, Mutex};

use codeagent_plugin_session_management::codeagent::session_history::SessionHistory;
use context_management_contracts::session::MessageId;
use context_management_contracts::session::file_backup::DiffStats;
use context_management_contracts::session::session_history::{
    BackupService, CheckpointCtx, EffectRange, EffectRollbackReport, HistoryError,
    ReversibleEffect, SessionHistoryApi,
};
use core_contracts::SessionId;
use futures_executor::block_on;
use serde_json::{Value, json};

/// 测试夹具：被测业务实例 + 固定会话。
struct Harness {
    history: SessionHistory,
    session: SessionId,
}

impl Harness {
    fn new() -> Self {
        Self {
            history: SessionHistory::new(),
            session: SessionId::from("session-history"),
        }
    }

    fn register(&self, service: &FakeService) {
        self.history
            .register_backup_service(Box::new(service.clone()))
            .expect("the registry accepts a backup service");
    }

    fn record(
        &self,
        message_id: &str,
        service_key: &str,
        payload: Value,
    ) -> Result<(), HistoryError> {
        block_on(self.history.record_effect(
            &self.session,
            MessageId(message_id.to_string()),
            effect(message_id, service_key, payload),
        ))
    }

    fn effects(&self, from: &str, to: Option<&str>) -> Vec<ReversibleEffect> {
        self.history
            .get_effects(
                &self.session,
                EffectRange {
                    from: MessageId(from.to_string()),
                    to: to.map(|to| MessageId(to.to_string())),
                },
            )
            .expect("effects query succeeds")
    }

    fn revert(&self, from: &str, to: Option<&str>) -> EffectRollbackReport {
        block_on(self.history.revert_effects(
            &self.session,
            MessageId(from.to_string()),
            to.map(|to| MessageId(to.to_string())),
        ))
        .expect("revert aggregates without aborting")
    }

    fn checkpoint(&self, message_id: &str, step_id: Option<&str>) {
        block_on(self.history.record_checkpoint(
            &self.session,
            MessageId(message_id.to_string()),
            "user_message",
            Some("turn-1"),
            Some(MessageId(message_id.to_string())),
            step_id,
        ))
        .expect("checkpoint dispatch is fail-soft");
    }
}

fn effect(message_id: &str, service_key: &str, payload: Value) -> ReversibleEffect {
    ReversibleEffect {
        message_id: MessageId(message_id.to_string()),
        service_key: service_key.to_string(),
        payload,
        recorded_at: "2026-12-01T00:00:00.000Z".to_string(),
        description: format!("undo {service_key}"),
    }
}

/// 合并结果的紧凑视图：`(message_id, service_key, payload)`。
fn triples(effects: Vec<ReversibleEffect>) -> Vec<(String, String, Value)> {
    effects
        .into_iter()
        .map(|effect| (effect.message_id.0, effect.service_key, effect.payload))
        .collect()
}

/// 记录型变更服务：`persisted` 模拟服务侧已落盘的记录，`effects_in_range` 原样返回，
/// `rollback` 成功后把对应记录标记为已回退（从 `persisted` 移除）。
#[derive(Clone)]
struct FakeService {
    key: &'static str,
    state: Arc<Mutex<FakeState>>,
}

#[derive(Default)]
struct FakeState {
    /// 服务侧持久化记录，`effects_in_range` 原样返回。
    persisted: Vec<ReversibleEffect>,
    /// `effects_in_range` 收到的回退范围，按调用顺序。
    queries: Vec<(MessageId, Option<MessageId>)>,
    /// 为真时范围查询失败。
    fail_query: bool,
    /// 每次成功回退的载荷，按调用顺序。
    rollbacks: Vec<Value>,
    /// 为真时所有回退都失败（单条失败路径）。
    fail_rollback: bool,
    /// 为真时载荷含 `fail: true` 的那条回退失败，其余照常。
    fail_payload: bool,
    /// 自定义回退报告；`None` 时按一条成功回退报告。
    report: Option<EffectRollbackReport>,
    /// 每次检查点调用的上下文（含失败的那次）。
    checkpoints: Vec<CheckpointCtx>,
    /// 检查点钩子的调用次数（失败也计次）。
    checkpoint_calls: usize,
    /// 为真时检查点钩子失败。
    fail_checkpoint: bool,
}

impl FakeService {
    fn new(key: &'static str) -> Self {
        Self {
            key,
            state: Arc::new(Mutex::new(FakeState::default())),
        }
    }

    fn with_report(key: &'static str, report: EffectRollbackReport) -> Self {
        Self::new(key).configure(|state| state.report = Some(report))
    }

    fn configure(self, update: impl FnOnce(&mut FakeState)) -> Self {
        update(&mut self.locked());
        self
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn queries(&self) -> Vec<(MessageId, Option<MessageId>)> {
        self.locked().queries.clone()
    }

    fn rollbacks(&self) -> Vec<Value> {
        self.locked().rollbacks.clone()
    }

    fn checkpoints(&self) -> Vec<CheckpointCtx> {
        self.locked().checkpoints.clone()
    }

    fn checkpoint_calls(&self) -> usize {
        self.locked().checkpoint_calls
    }

    fn service_error(&self, what: &str) -> HistoryError {
        HistoryError::Service(self.key.to_string(), format!("{what} rejected"))
    }
}

impl BackupService for FakeService {
    fn service_key(&self) -> &'static str {
        self.key
    }

    fn effects_in_range(
        &self,
        _session_id: &SessionId,
        from: &MessageId,
        to: Option<&MessageId>,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        let mut state = self.locked();
        state.queries.push((from.clone(), to.cloned()));
        if state.fail_query {
            return Err(self.service_error("query"));
        }
        Ok(state.persisted.clone())
    }

    fn rollback(
        &self,
        _session_id: &SessionId,
        effect: &ReversibleEffect,
    ) -> Result<EffectRollbackReport, HistoryError> {
        let mut state = self.locked();
        if state.fail_rollback || (state.fail_payload && effect.payload["fail"] == true) {
            return Err(self.service_error("rollback"));
        }
        let rolled = effect.payload.clone();
        state.rollbacks.push(rolled);
        // 服务侧记录由服务自己标记 reverted：回退成功后移除对应持久化记录。
        let identity = (effect.message_id.clone(), effect.payload.to_string());
        state.persisted.retain(|persisted| {
            (persisted.message_id.clone(), persisted.payload.to_string()) != identity
        });
        Ok(state
            .report
            .clone()
            .unwrap_or_else(|| EffectRollbackReport {
                rolled_back: 1,
                ..EffectRollbackReport::default()
            }))
    }

    fn checkpoint(&self, _session_id: &SessionId, ctx: &CheckpointCtx) -> Result<(), HistoryError> {
        let mut state = self.locked();
        state.checkpoint_calls += 1;
        if state.fail_checkpoint {
            return Err(self.service_error("checkpoint"));
        }
        state.checkpoints.push(ctx.clone());
        Ok(())
    }

    fn restore(&self, _session_id: &SessionId) -> Result<(), HistoryError> {
        // 会话恢复不再重建 effects 注册表，也不再分发该钩子：这里只为满足契约签名。
        Ok(())
    }
}

#[test]
fn recording_the_same_message_appends_instead_of_overwriting() {
    let h = Harness::new();
    h.record("msg-1", "file", json!({ "file": "a" }))
        .expect("recording only touches the in-memory registry");
    h.record("msg-1", "shell", json!({ "shell": "b" }))
        .expect("a second effect on the same anchor appends");

    assert_eq!(
        triples(h.effects("msg-1", None)),
        [
            (
                "msg-1".to_string(),
                "file".to_string(),
                json!({ "file": "a" })
            ),
            (
                "msg-1".to_string(),
                "shell".to_string(),
                json!({ "shell": "b" })
            ),
        ]
    );
}

#[test]
fn get_effects_merges_service_records_after_the_memory_registry_and_dedups() {
    let h = Harness::new();
    // 服务侧记录与内存第二条完全同键（message_id + service_key + payload），时间与说明不同也不影响去重；
    // 第三条只在服务侧存在，必须被补充进来。
    let mut duplicated = effect("msg-2", "file", json!({ "hash": "abc@v1" }));
    duplicated.recorded_at = "2026-12-02T00:00:00.000Z".to_string();
    duplicated.description = "service side record".to_string();
    let file = FakeService::new("file").configure(|state| {
        state.persisted = vec![
            duplicated,
            effect("msg-3", "file", json!({ "hash": "def@v1" })),
        ];
    });
    h.register(&file);
    h.record("msg-1", "file", json!({ "hash": "aaa@v1" }))
        .expect("memory registration succeeds");
    h.record("msg-2", "file", json!({ "hash": "abc@v1" }))
        .expect("memory registration succeeds");
    h.record("msg-2", "build", json!({ "n": 2 }))
        .expect("memory registration succeeds");

    assert_eq!(
        triples(h.effects("msg-1", None)),
        [
            (
                "msg-1".to_string(),
                "file".to_string(),
                json!({ "hash": "aaa@v1" })
            ),
            (
                "msg-2".to_string(),
                "file".to_string(),
                json!({ "hash": "abc@v1" })
            ),
            ("msg-2".to_string(), "build".to_string(), json!({ "n": 2 })),
            (
                "msg-3".to_string(),
                "file".to_string(),
                json!({ "hash": "def@v1" })
            ),
        ],
        "memory keeps registration order and the service only fills in missing entries"
    );
    assert_eq!(
        file.queries(),
        vec![(MessageId("msg-1".to_string()), None)],
        "the revert range is forwarded to the service as-is"
    );
}

#[test]
fn get_effects_skips_a_service_whose_query_fails() {
    let h = Harness::new();
    let broken = FakeService::new("broken").configure(|state| state.fail_query = true);
    let file = FakeService::new("file").configure(|state| {
        state.persisted = vec![effect("msg-2", "file", json!({ "hash": "b@v1" }))];
    });
    h.register(&broken);
    h.register(&file);
    h.record("msg-1", "file", json!({ "hash": "a@v1" }))
        .expect("memory registration succeeds");

    assert_eq!(
        triples(h.effects("msg-1", None)),
        [
            (
                "msg-1".to_string(),
                "file".to_string(),
                json!({ "hash": "a@v1" })
            ),
            (
                "msg-2".to_string(),
                "file".to_string(),
                json!({ "hash": "b@v1" })
            ),
        ],
        "a failing service query degrades to warn and is skipped"
    );
}

#[test]
fn get_effects_slices_the_memory_range_and_misses_yield_nothing() {
    let h = Harness::new();
    for message in ["msg-1", "msg-2", "msg-3", "msg-4"] {
        h.record(message, "file", json!({ "message": message }))
            .expect("memory registration succeeds");
    }

    let payloads = |effects: Vec<ReversibleEffect>| {
        effects
            .into_iter()
            .map(|effect| effect.payload["message"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };

    assert_eq!(
        payloads(h.effects("msg-2", Some("msg-3"))),
        ["msg-2", "msg-3"]
    );
    assert_eq!(
        payloads(h.effects("msg-2", None)),
        ["msg-2", "msg-3", "msg-4"]
    );
    assert_eq!(payloads(h.effects("msg-1", Some("msg-1"))), ["msg-1"]);
    // 起点未命中任何登记：空列表。
    assert!(h.effects("unknown", None).is_empty());
    // 终点未命中任何登记：空列表。
    assert!(h.effects("msg-1", Some("unknown")).is_empty());
    // 区间倒置：空列表。
    assert!(h.effects("msg-4", Some("msg-2")).is_empty());
}

#[test]
fn revert_dispatches_effects_only_persisted_by_the_service() {
    let h = Harness::new();
    let file = FakeService::new("file").configure(|state| {
        state.persisted = vec![effect("msg-2", "file", json!({ "hash": "abc@v1" }))];
    });
    h.register(&file);

    // 进程内从未 record_effect：只能靠服务侧持久化记录回退。
    let report = h.revert("msg-2", None);

    assert_eq!(file.rollbacks(), vec![json!({ "hash": "abc@v1" })]);
    assert_eq!(report.rolled_back, 1);
    assert_eq!(report.skipped, 0);
    assert!(
        h.effects("msg-2", None).is_empty(),
        "the service marks its own records reverted"
    );
}

#[test]
fn revert_keeps_going_after_unknown_services_and_failed_effects() {
    let h = Harness::new();
    let file = FakeService::new("file").configure(|state| {
        state.fail_payload = true;
        state.persisted = vec![
            effect("msg-1", "file", json!({ "n": 1 })),
            effect("msg-1", "file", json!({ "n": 2, "fail": true })),
            effect("msg-1", "file", json!({ "n": 3 })),
        ];
    });
    h.register(&file);
    h.record("msg-1", "ghost", json!({ "n": 4 }))
        .expect("memory registration succeeds");

    let report = h.revert("msg-1", None);

    // 后登记的先回退：3 → 2（失败）→ 1 → ghost（服务未注册）。
    assert_eq!(file.rollbacks(), vec![json!({ "n": 3 }), json!({ "n": 1 })]);
    assert_eq!(report.rolled_back, 2);
    assert_eq!(report.skipped, 2);
    // 回退成功的内存记录被移除，未知服务的记录保留；服务侧只剩失败的那条。
    assert_eq!(
        triples(h.effects("msg-1", None)),
        [
            ("msg-1".to_string(), "ghost".to_string(), json!({ "n": 4 })),
            (
                "msg-1".to_string(),
                "file".to_string(),
                json!({ "n": 2, "fail": true })
            ),
        ]
    );
}

#[test]
fn revert_aggregates_diff_stats_and_the_latest_checkpoint() {
    let h = Harness::new();
    let file = FakeService::with_report(
        "file",
        EffectRollbackReport {
            rolled_back: 1,
            diff_stats: Some(DiffStats {
                files_changed: vec!["a.rs".into()],
                insertions: 3,
                deletions: 1,
            }),
            ..EffectRollbackReport::default()
        },
    );
    let shell = FakeService::with_report(
        "shell",
        EffectRollbackReport {
            rolled_back: 1,
            diff_stats: Some(DiffStats {
                files_changed: vec!["a.rs".into(), "b.rs".into()],
                insertions: 2,
                deletions: 0,
            }),
            ..EffectRollbackReport::default()
        },
    );
    h.register(&file);
    h.register(&shell);
    h.record("msg-1", "file", json!({ "n": 1 }))
        .expect("memory registration succeeds");
    h.record("msg-2", "shell", json!({ "n": 2 }))
        .expect("memory registration succeeds");
    h.checkpoint("msg-2", Some("step-1"));

    let report = h.revert("msg-1", None);

    assert_eq!(report.rolled_back, 2);
    assert_eq!(report.skipped, 0);
    assert_eq!(report.checkpoint_reason.as_deref(), Some("user_message"));
    assert_eq!(report.checkpoint_step_id.as_deref(), Some("step-1"));
    let stats = report.diff_stats.expect("diff stats merge");
    // 先处理的 shell 提供报告基底，file 追加去重后的文件与计数。
    assert_eq!(
        stats.files_changed,
        vec![
            std::path::PathBuf::from("a.rs"),
            std::path::PathBuf::from("b.rs")
        ]
    );
    assert_eq!((stats.insertions, stats.deletions), (5, 1));
}

#[test]
fn record_checkpoint_dispatches_to_every_registered_service() {
    let h = Harness::new();
    let healthy = FakeService::new("file");
    let failing = FakeService::new("shell").configure(|state| state.fail_checkpoint = true);
    h.register(&healthy);
    h.register(&failing);

    h.checkpoint("msg-1", Some("step-1"));

    let checkpoints = healthy.checkpoints();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].message_id, MessageId("msg-1".to_string()));
    assert_eq!(checkpoints[0].reason, "user_message");
    assert_eq!(checkpoints[0].label.as_deref(), Some("turn-1"));
    assert_eq!(
        checkpoints[0].cut_message_id,
        Some(MessageId("msg-1".to_string()))
    );
    assert_eq!(checkpoints[0].step_id.as_deref(), Some("step-1"));
    // 失败的服务同样收到分发，只是没有记录；分发本身不失败。
    assert_eq!(failing.checkpoint_calls(), 1);
    assert!(failing.checkpoints().is_empty());
}

#[test]
fn re_registering_a_service_key_overrides_the_previous_service() {
    let h = Harness::new();
    let first = FakeService::new("file");
    let second = FakeService::new("file").configure(|state| {
        state.persisted = vec![effect("msg-1", "file", json!({ "n": 1 }))];
    });
    h.register(&first);
    h.register(&second);

    let report = h.revert("msg-1", None);

    assert_eq!(report.rolled_back, 1);
    assert!(
        first.queries().is_empty() && first.rollbacks().is_empty(),
        "the overridden service must neither be queried nor dispatched"
    );
    assert_eq!(second.rollbacks(), vec![json!({ "n": 1 })]);
}

#[test]
fn forget_session_clears_memory_effects_and_checkpoints() {
    let h = Harness::new();
    let file = FakeService::new("file");
    h.register(&file);
    h.record("msg-1", "file", json!({ "n": 1 }))
        .expect("memory registration succeeds");
    h.checkpoint("msg-1", Some("step-1"));

    h.history.forget_session(&h.session);

    assert!(h.effects("msg-1", None).is_empty());
    let report = h.revert("msg-1", None);
    assert!(
        report.checkpoint_reason.is_none(),
        "关闭或删除后检查点历史不再保留"
    );
}
