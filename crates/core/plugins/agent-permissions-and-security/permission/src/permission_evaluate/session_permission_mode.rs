//! 会话权限模式管理：保存当前模式、plan 前置模式和会话路径缓存，处理切换、恢复、并发提交与命令回执。
use super::config::{ReadPermissionSettings, ReadSessionDirectory, StoreSessionPermissionMode};
use crate::contracts::permission::*;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
};

/// 默认权限模式的 ID。
pub const DEFAULT_MODE_ID: &str = "default";
/// 模式变化后的通知入口。
type ModeListener = Arc<dyn Fn(&SessionSnapshot) + Send + Sync>;

/// plan 模式的 ID。
pub const PLAN_MODE_ID: &str = "plan";

#[derive(Default)]
struct SessionData {
    // 权限模块自己的状态表：键包含 subject、workspace、session，值保存该会话的权限状态。
    sessions: BTreeMap<EvaluationScope, SessionSnapshot>,
    // 带版本的切换命令回执，供重复提交时重放。
    receipts: BTreeMap<(EvaluationScope, String), (u64, String, ModeSelectionReceipt)>,
}

/// ManageSessionPermissionMode 的具体实现，负责管理本权限插件内的会话权限状态。
pub struct SessionPermissionMode {
    modes: Arc<dyn GetPermissionMode>,
    settings: Option<Arc<dyn ReadPermissionSettings>>,
    directory: Option<Arc<dyn ReadSessionDirectory>>,
    // 会话权限模式的持久化入口：查询不到时读取，更新时同步写入。
    store: Option<Arc<dyn StoreSessionPermissionMode>>,
    default_paths: SessionPaths,
    data: Mutex<SessionData>,
    // 模式发生变化后的通知入口，由插件装配提供，用于发布 permission.mode_changed 事件。
    mode_listener: Option<ModeListener>,
    // 所有写操作共用这把锁，保证新增、切换、恢复、删除和带版本的切换按顺序提交。
    write: tokio::sync::Mutex<()>,
}

impl SessionPermissionMode {
    /// 按会话 ID 找到这个会话的权限记录，不会建立新记录。
    pub fn find_session_permission_mode(&self, session_id: &str) -> Option<SessionSnapshot> {
        self.lock()
            .ok()?
            .sessions
            .values()
            .find(|snapshot| snapshot.scope.session == session_id)
            .cloned()
    }

    /// 按会话 ID 找到记录所在的作用域；这个会话还没有记录时，使用只含会话 ID 的作用域。
    fn scope_of_session(&self, session_id: &str) -> EvaluationScope {
        self.lock()
            .ok()
            .and_then(|data| {
                data.sessions
                    .values()
                    .find(|snapshot| snapshot.scope.session == session_id)
                    .map(|snapshot| snapshot.scope.clone())
            })
            .unwrap_or_else(|| EvaluationScope {
                subject: "*".into(),
                workspace: None,
                session: session_id.to_owned(),
            })
    }

    /// 使用模式查询接口和两个可选的读取入口创建实例。
    pub fn new(
        modes: Arc<dyn GetPermissionMode>,
        settings: Option<Arc<dyn ReadPermissionSettings>>,
        store: Option<Arc<dyn StoreSessionPermissionMode>>,
        directory: Option<Arc<dyn ReadSessionDirectory>>,
        default_working_directory: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            modes,
            settings,
            store,
            directory,
            default_paths: SessionPaths {
                working_directory: default_working_directory,
                ..SessionPaths::default()
            },
            data: Mutex::new(SessionData::default()),
            write: tokio::sync::Mutex::new(()),
            mode_listener: None,
        }
    }

    /// 设置模式变化后的通知入口。
    pub fn with_mode_listener(mut self, listener: ModeListener) -> Self {
        self.mode_listener = Some(listener);
        self
    }

    // 模式确实发生变化后调用通知入口。
    fn notify_mode_changed(&self, snapshot: &SessionSnapshot) {
        if let Some(listener) = &self.mode_listener {
            listener(snapshot);
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, SessionData>, PermissionError> {
        self.data
            .lock()
            .map_err(|_| PermissionError::StoreFailure("session state poisoned".into()))
    }

    fn validate_scope(scope: &EvaluationScope) -> Result<(), PermissionError> {
        if scope.subject.trim().is_empty() || scope.session.trim().is_empty() {
            return Err(PermissionError::InvalidRequest(
                "empty session scope".into(),
            ));
        }
        Ok(())
    }

    fn validate_target(mode: String) -> Result<String, PermissionError> {
        let trimmed = mode.trim();
        if trimmed.is_empty() {
            return Err(PermissionError::InvalidRequest(
                "empty permission mode".into(),
            ));
        }
        Ok(trimmed.to_owned())
    }

    // 读取配置里的默认模式。没有读取入口、未配置或读取失败时都使用 default。
    async fn read_default_mode(&self) -> String {
        let configured = match &self.settings {
            Some(reader) => reader
                .read_permission_settings(None)
                .await
                .ok()
                .and_then(|settings| settings.default_mode),
            None => None,
        };
        configured
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MODE_ID.to_owned())
    }

    // 向会话模块查询会话的工作目录并缓存；查不到时使用默认目录。
    async fn read_session_paths(&self, scope: &EvaluationScope) -> SessionPaths {
        let directory = match &self.directory {
            // 查询失败时使用默认目录。
            Some(reader) => reader
                .read_session_directory(&scope.session)
                .await
                .unwrap_or(None),
            None => None,
        }
        .or_else(|| self.default_paths.working_directory.clone());
        SessionPaths {
            // 会话模块目前只提供当前工作目录；原始工作目录暂按同一目录记录。
            working_directory: directory.clone(),
            original_working_directory: directory,
        }
    }

    // 把内存里的最新模式同步写入会话元数据。内存已经更新；写入失败时把错误返回给调用方。
    async fn persist_mode(&self, snapshot: &SessionSnapshot) -> Result<(), PermissionError> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        store
            .save_permission_mode(&snapshot.scope.session, &snapshot.binding.mode_id)
            .await
            .map_err(|error| PermissionError::StoreFailure(error.to_string()))
    }

    // 计算切换到 target 之后的 plan 前置记录：进入 plan 时记住原模式，重复进入不覆盖，离开 plan 时清除。
    fn next_pre_plan(previous: Option<&SessionSnapshot>, target: &str) -> Option<ModeBinding> {
        let previous = previous?;
        if target != PLAN_MODE_ID {
            return None;
        }
        if previous.binding.mode_id == PLAN_MODE_ID {
            previous.pre_plan_mode.clone()
        } else {
            Some(previous.binding.clone())
        }
    }

    // 准备目标模式的状态：调用旧模式的退出逻辑和目标模式的进入逻辑，并检查目标模式可用。
    // 只计算新状态，不修改内存；任何一步失败都不会影响已有记录。
    async fn prepare(
        &self,
        scope: &EvaluationScope,
        previous: Option<&SessionSnapshot>,
        target: &str,
    ) -> Result<SessionSnapshot, PermissionError> {
        let mode = self.modes.get_permission_mode(target).await?;
        let descriptor = mode.descriptor();
        if descriptor.mode_id.trim().is_empty() || descriptor.state_schema.trim().is_empty() {
            return Err(PermissionError::InvalidRequest(
                "empty mode descriptor".into(),
            ));
        }
        let old_mode = match previous {
            Some(old) => match self.modes.get_permission_mode(&old.binding.mode_id).await {
                Ok(m) if m.descriptor().state_schema == old.binding.state_schema => Some(m),
                Ok(_) | Err(PermissionError::ModeUnavailable(_)) => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        let transition = ModeTransition {
            scope: scope.clone(),
            previous_mode: previous.map(|s| s.binding.mode_id.clone()),
            previous_available: old_mode.is_some(),
            target_mode: target.to_owned(),
        };
        let old_state = previous.map(|s| s.state.clone()).unwrap_or(Value::Null);
        if let Some(old) = &old_mode {
            old.on_exit(&transition, old_state).await?;
        }
        let state = mode.on_enter(&transition, Value::Null).await?;
        let next = SessionSnapshot {
            scope: scope.clone(),
            revision: previous.map(|s| s.revision).unwrap_or(0),
            binding: ModeBinding {
                mode_id: target.to_owned(),
                state_schema: descriptor.state_schema.clone(),
            },
            state,
            pre_plan_mode: Self::next_pre_plan(previous, target),
            session_paths: match previous {
                Some(old) => old.session_paths.clone(),
                None => self.read_session_paths(scope).await,
            },
        };
        // 准备期间模式可能已被替换，提交前再确认一次格式和可用性。
        let current = self
            .modes
            .get_permission_mode(target)
            .await
            .map_err(|_| PermissionError::StateConflict)?;
        if current.descriptor().state_schema != descriptor.state_schema {
            return Err(PermissionError::ModeStateIncompatible);
        }
        if !current.is_available(&next).await? {
            return Err(PermissionError::ModeUnavailable(target.to_owned()));
        }
        Ok(next)
    }

    // 把准备好的状态写入内存。expected 为 Some 时要求现有记录的版本与它一致。
    fn commit(
        &self,
        mut next: SessionSnapshot,
        expected: Option<u64>,
    ) -> Result<SessionSnapshot, PermissionError> {
        let mut data = self.lock()?;
        let scope = next.scope.clone();
        if let Some(expected) = expected
            && data.sessions.get(&scope).map(|s| s.revision) != Some(expected)
        {
            return Err(PermissionError::StateConflict);
        }
        if expected.is_some() {
            next.revision = next.revision.checked_add(1).ok_or_else(|| {
                PermissionError::StoreFailure("session revision exhausted".into())
            })?;
        }
        data.sessions.insert(scope, next.clone());
        drop(data);
        // 只有带版本检查的提交才是模式变化；首次建立记录不算切换。
        if expected.is_some() {
            self.notify_mode_changed(&next);
        }
        Ok(next)
    }

    // 内存里没有记录时建立会话记录。explicit 为 None 时先从会话元数据读取已保存的模式；
    // 读取不到才视为新会话，使用配置默认模式并把结果保存回去。
    async fn initialize(
        &self,
        scope: &EvaluationScope,
        explicit: Option<String>,
    ) -> Result<SessionSnapshot, PermissionError> {
        // 明确指定初始模式时同样要写入会话元数据，保证内存和保存的值一致。
        let mut save_needed = explicit.is_some();
        let target = match &explicit {
            Some(target) => target.clone(),
            None => {
                let stored = match &self.store {
                    Some(store) => store.load_permission_mode(&scope.session).await?,
                    None => None,
                };
                match stored {
                    Some(mode) => mode,
                    // 元数据里也没有记录：按新会话处理，使用默认模式并保存。
                    None => {
                        save_needed = true;
                        self.read_default_mode().await
                    }
                }
            }
        };
        let prepared = self.prepare(scope, None, &target).await;
        let next = match prepared {
            Ok(next) => next,
            Err(_) if explicit.is_none() && target != DEFAULT_MODE_ID => {
                // 保存的模式当前不可用：回退 default，并把回退结果保存。
                save_needed = true;
                self.prepare(scope, None, DEFAULT_MODE_ID).await?
            }
            Err(error) => return Err(error),
        };
        // 先保存，保存失败时不建立内存记录。
        if save_needed {
            self.persist_mode(&next).await?;
        }
        self.commit(next, None)
    }

    // 把已有记录切换到目标模式。目标与当前模式相同时原样返回，不改变版本。
    async fn switch(
        &self,
        scope: &EvaluationScope,
        old: &SessionSnapshot,
        target: &str,
    ) -> Result<SessionSnapshot, PermissionError> {
        if old.binding.mode_id == target {
            return Ok(old.clone());
        }
        let next = self.prepare(scope, Some(old), target).await?;
        // 先保存，保存失败时内存里的模式不变。
        self.persist_mode(&next).await?;
        self.commit(next, Some(old.revision))
    }

    // 带版本检查和命令回执的切换：相同命令重复提交返回原回执，不同内容返回冲突。
    async fn select(
        &self,
        scope: &EvaluationScope,
        expected: u64,
        target: &str,
        command: &str,
    ) -> Result<ModeSelectionReceipt, PermissionError> {
        let _write = self.write.lock().await;
        let old = {
            let data = self.lock()?;
            if let Some((revision, mode, receipt)) =
                data.receipts.get(&(scope.clone(), command.to_owned()))
            {
                return if *revision == expected && mode == target {
                    Ok(receipt.clone())
                } else {
                    Err(PermissionError::IdempotencyConflict)
                };
            }
            let old = data
                .sessions
                .get(scope)
                .cloned()
                .ok_or(PermissionError::SessionNotFound)?;
            if old.revision != expected {
                return Err(PermissionError::StateConflict);
            }
            old
        };
        let next = if old.binding.mode_id == target {
            old.clone()
        } else {
            let mut next = self.prepare(scope, Some(&old), target).await?;
            next.revision = old.revision.checked_add(1).ok_or_else(|| {
                PermissionError::StoreFailure("session revision exhausted".into())
            })?;
            next
        };
        let receipt = ModeSelectionReceipt {
            command_key: command.to_owned(),
            revision: next.revision,
            mode_id: target.to_owned(),
        };
        // 先在不改动内存的情况下检查回执和版本，再保存；保存成功后才更新内存。
        {
            let data = self.lock()?;
            if let Some((revision, mode, receipt)) =
                data.receipts.get(&(scope.clone(), command.to_owned()))
            {
                return if *revision == expected && mode == target {
                    Ok(receipt.clone())
                } else {
                    Err(PermissionError::IdempotencyConflict)
                };
            }
            if data.sessions.get(scope).map(|s| s.revision) != Some(expected) {
                return Err(PermissionError::StateConflict);
            }
        }
        // 保存失败时内存不变、不发通知，调用方看到失败就是没有切换。
        self.persist_mode(&next).await?;
        {
            let mut data = self.lock()?;
            // 保存期间版本可能被其他操作改掉，提交前再检查一次。
            if data.sessions.get(scope).map(|s| s.revision) != Some(expected) {
                return Err(PermissionError::StateConflict);
            }
            data.sessions.insert(scope.clone(), next.clone());
            data.receipts.insert(
                (scope.clone(), command.to_owned()),
                (expected, target.to_owned(), receipt.clone()),
            );
        }
        self.notify_mode_changed(&next);
        Ok(receipt)
    }
}

impl ManageSessionPermissionMode for SessionPermissionMode {
    fn set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        mode: Option<String>,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            Self::validate_scope(&scope)?;
            let target = match mode {
                Some(mode) => Some(Self::validate_target(mode)?),
                None => None,
            };
            let _write = self.write.lock().await;
            let current = self.lock()?.sessions.get(&scope).cloned();
            match (current, target) {
                (Some(old), None) => Ok(old),
                (None, target) => self.initialize(&scope, target).await,
                (Some(old), Some(target)) => self.switch(&scope, &old, &target).await,
            }
        })
    }

    fn get_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        // 首次建立记录时向会话模块查询工作目录，查询不到时使用默认工作目录。
        Box::pin(async move {
            Self::validate_scope(&scope)?;
            let _write = self.write.lock().await;
            if let Some(old) = self.lock()?.sessions.get(&scope).cloned() {
                return Ok(old);
            }
            self.initialize(&scope, None).await
        })
    }

    fn restore_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            Self::validate_scope(&scope)?;
            let _write = self.write.lock().await;
            let existing = self.lock()?.sessions.get(&scope).cloned();
            let current = match existing {
                Some(old) => old,
                None => self.initialize(&scope, None).await?,
            };
            if current.binding.mode_id != PLAN_MODE_ID {
                return Ok(current);
            }
            let target = current
                .pre_plan_mode
                .as_ref()
                .map(|binding| binding.mode_id.clone())
                .unwrap_or_else(|| DEFAULT_MODE_ID.to_owned());
            self.switch(&scope, &current, &target).await
        })
    }

    fn remove_session_permission_mode(&self, scope: EvaluationScope) -> PermissionFuture<'_, ()> {
        Box::pin(async move {
            let _write = self.write.lock().await;
            let mut data = self.lock()?;
            data.sessions.remove(&scope);
            data.receipts.retain(|(s, _), _| *s != scope);
            Ok(())
        })
    }

    fn query_session_permission_mode(&self, session_id: &str) -> PermissionFuture<'_, String> {
        // 先复制会话 ID，异步块不借用入参。
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let scope = self.scope_of_session(&session_id);
            Ok(self
                .get_session_permission_mode(scope)
                .await?
                .binding
                .mode_id)
        })
    }

    fn switch_session_permission_mode<'a>(
        &'a self,
        session_id: &'a str,
        new_mode: &'a str,
    ) -> PermissionFuture<'a, String> {
        Box::pin(async move {
            let scope = self.scope_of_session(session_id);
            match self
                .set_session_permission_mode(scope.clone(), Some(new_mode.to_owned()))
                .await
            {
                Ok(snapshot) => Ok(snapshot.binding.mode_id),
                // 门控不通过时返回原来的模式，不返回错误。
                Err(PermissionError::ModeUnavailable(_)) => Ok(self
                    .get_session_permission_mode(scope)
                    .await?
                    .binding
                    .mode_id),
                Err(error) => Err(error),
            }
        })
    }

    fn compare_and_set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        revision: u64,
        mode: String,
        command_key: String,
    ) -> PermissionFuture<'_, ModeSelectionReceipt> {
        Box::pin(async move {
            Self::validate_scope(&scope)?;
            let target = Self::validate_target(mode)?;
            if command_key.trim().is_empty() {
                return Err(PermissionError::InvalidRequest(
                    "empty selection command".into(),
                ));
            }
            self.select(&scope, revision, &target, command_key.trim())
                .await
        })
    }
}

impl SessionPermissionMode {
    /// 会话销毁时删除该会话的全部权限记录。
    pub async fn remove_session_permission_modes(
        &self,
        session_id: &str,
    ) -> Result<(), PermissionError> {
        let _write = self.write.lock().await;
        let mut data = self.lock()?;
        data.sessions.retain(|scope, _| scope.session != session_id);
        data.receipts
            .retain(|(scope, _), _| scope.session != session_id);
        Ok(())
    }
}
