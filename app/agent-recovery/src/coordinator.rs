//! 恢复扫描和恢复计划应用协调。

use crate::apply::validate_plan;
use crate::model::{RecoveryError, RecoveryPlan, StartupState};
use crate::plan::build_actions;
use agent_app::AppState;
use agent_contracts::SessionId;
use agent_storage_sqlite::{RecoveryReport, RecoveryState, SqliteStore, StorageError};

#[derive(Clone, Debug)]
pub struct RecoveryCoordinator {
    expected_schema_version: String,
    last_plan: Option<RecoveryPlan>,
}

impl RecoveryCoordinator {
    /// 创建带固定快照 Schema 版本的启动恢复协调器。
    pub fn new(expected_schema_version: impl Into<String>) -> Self {
        Self {
            expected_schema_version: expected_schema_version.into(),
            last_plan: None,
        }
    }

    /// 扫描持久化状态并生成恢复动作。该操作只读且可重复执行。
    pub fn scan(&mut self, store: &SqliteStore) -> Result<RecoveryPlan, RecoveryError> {
        let (plan, _) = self.load_plan(store)?;
        self.last_plan = Some(plan.clone());
        Ok(plan)
    }

    /// 先验证全局队列，再提交各会话的恢复隔离。供插件和单体入口共用。
    pub fn synchronize_startup(&self, store: &SqliteStore) -> Result<RecoveryReport, StorageError> {
        store.validate_turn_queue()?;
        store.synchronize_session_recovery(&self.expected_schema_version)
    }

    /// 返回最近一次扫描结果，便于状态面板重复读取而不重新扫描数据库。
    pub fn last_plan(&self) -> Option<&RecoveryPlan> {
        self.last_plan.as_ref()
    }

    /// 在服务开始接收写请求前重新扫描，然后将仍然有效的计划应用到内存。
    pub fn apply_plan(
        &self,
        store: &SqliteStore,
        plan: &RecoveryPlan,
        app: &mut AppState,
    ) -> Result<usize, RecoveryError> {
        let (current_plan, persisted_sessions) = self.load_plan(store)?;
        // 使用当前持久状态核对全部动作，防止失效计划恢复已结案或不存在的 Turn。
        if *plan != current_plan {
            return Err(RecoveryError::InvalidPlan(
                "plan does not match current persisted recovery state".to_owned(),
            ));
        }
        let actions = validate_plan(&current_plan, &persisted_sessions, app)?;
        for session_id in persisted_sessions {
            app.restore_session(SessionId::from(session_id));
        }
        for action in &actions {
            action.apply(app)?;
        }
        Ok(actions.len())
    }

    fn load_plan(&self, store: &SqliteStore) -> Result<(RecoveryPlan, Vec<String>), RecoveryError> {
        let report = store.scan_recovery(&self.expected_schema_version)?;
        let plan = RecoveryPlan {
            state: if report.state == RecoveryState::Ready {
                StartupState::Ready
            } else {
                StartupState::Maintenance
            },
            sessions_checked: report.sessions_checked,
            actions: build_actions(report.state, &report.recoverable_turns),
            issues: report.issues,
        };
        let session_ids = report
            .last_sequence_by_session
            .into_iter()
            .map(|(session_id, _)| session_id)
            .collect();
        Ok((plan, session_ids))
    }
}
