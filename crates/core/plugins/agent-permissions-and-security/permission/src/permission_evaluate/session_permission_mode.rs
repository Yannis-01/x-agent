//! 会话权限模式管理：保存当前模式、plan 前置模式和会话路径缓存，处理切换、恢复、并发提交与命令回执。
use super::config::{ReadPermissionSettings, ReadSessionDirectory, StoreSessionPermissionMode};
use crate::contracts::permission::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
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
    // 权限模块自己的状态表：键是 sessionId，值保存该会话的权限状态。
    sessions: BTreeMap<String, SessionSnapshot>,
    // 带版本的切换命令及其第一次切换后的状态，供重复提交时返回。
    receipts: BTreeMap<(String, String), (u64, String, SessionSnapshot)>,
    // 创建会话时指定的权限模式：键是会话 ID，建立该会话的权限记录时作为初始模式。
    initial_modes: BTreeMap<String, String>,
    // 只存在于内存、没有转录的会话：权限模式只保存在内存，不读写会话元数据。
    in_memory_sessions: BTreeSet<String>,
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
        self.lock().ok()?.sessions.get(session_id).cloned()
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

    /// 记录创建会话时指定的权限模式；模式为空时不记录。
    pub fn set_initial_mode(&self, session_id: &str, mode: &str) {
        let mode = mode.trim();
        if mode.is_empty() {
            return;
        }
        if let Ok(mut data) = self.lock() {
            data.initial_modes
                .insert(session_id.to_owned(), mode.to_owned());
        }
    }

    /// 记录会话只存在于内存（没有转录）：后续权限状态只保存在内存，不读写会话元数据。
    /// `initial_mode` 作为首次初始化的候选模式；空白视为未指定。
    pub fn set_in_memory_session(&self, session_id: &str, initial_mode: Option<&str>) {
        let Ok(mut data) = self.lock() else {
            return;
        };
        data.in_memory_sessions.insert(session_id.to_owned());
        if let Some(mode) = initial_mode.map(str::trim).filter(|mode| !mode.is_empty()) {
            data.initial_modes
                .insert(session_id.to_owned(), mode.to_owned());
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

    fn validate_session_id(session_id: &str) -> Result<(), PermissionError> {
        if session_id.trim().is_empty() {
            return Err(PermissionError::InvalidRequest("empty session id".into()));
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

    fn is_in_memory(&self, session_id: &str) -> Result<bool, PermissionError> {
        Ok(self.lock()?.in_memory_sessions.contains(session_id))
    }

    fn initial_mode(&self, session_id: &str) -> Result<Option<String>, PermissionError> {
        Ok(self.lock()?.initial_modes.get(session_id).cloned())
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
    async fn read_session_paths(&self, session_id: &str) -> SessionPaths {
        let directory = match &self.directory {
            // 查询失败时使用默认目录。
            Some(reader) => reader
                .read_session_directory(session_id)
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
        // 无转录会话没有会话元数据可写，权限模式只留在内存里。
        if self.is_in_memory(&snapshot.session_id)? {
            return Ok(());
        }
        let Some(store) = &self.store else {
            return Ok(());
        };
        store
            .save_permission_mode(&snapshot.session_id, &snapshot.binding.mode_id)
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
        session_id: &str,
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
            session_id: session_id.to_owned(),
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
            session_id: session_id.to_owned(),
            revision: previous.map(|s| s.revision).unwrap_or(0),
            binding: ModeBinding {
                mode_id: target.to_owned(),
                state_schema: descriptor.state_schema.clone(),
            },
            state,
            pre_plan_mode: Self::next_pre_plan(previous, target),
            session_paths: match previous {
                Some(old) => old.session_paths.clone(),
                None => self.read_session_paths(session_id).await,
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
        let session_id = next.session_id.clone();
        if let Some(expected) = expected
            && data.sessions.get(&session_id).map(|s| s.revision) != Some(expected)
        {
            return Err(PermissionError::StateConflict);
        }
        if expected.is_some() {
            next.revision = next.revision.checked_add(1).ok_or_else(|| {
                PermissionError::StoreFailure("session revision exhausted".into())
            })?;
        }
        data.sessions.insert(session_id, next.clone());
        drop(data);
        // 只有带版本检查的提交才是模式变化；首次建立记录不算切换。
        if expected.is_some() {
            self.notify_mode_changed(&next);
        }
        Ok(next)
    }

    // 内存里没有记录时建立会话记录。explicit 为 None 时先从会话元数据读取已保存的模式；
    // 读取不到时使用创建会话时指定的模式；都没有才使用配置默认模式，并把结果保存回去。
    /// 会话此前被明确指定的模式，不建立记录：依次取会话元数据里保存的模式、创建会话时
    /// 指定的模式。两者都没有时返回 `None`，表示会话一直在使用配置的默认模式。
    async fn explicit_mode(&self, session_id: &str) -> Result<Option<String>, PermissionError> {
        if !self.is_in_memory(session_id)?
            && let Some(store) = &self.store
            && let Some(mode) = store.load_permission_mode(session_id).await?
        {
            return Ok(Some(mode));
        }
        self.initial_mode(session_id)
    }

    // 首次建立记录时的目标模式和是否需要写回会话元数据。
    // 无转录会话只从创建参数或默认模式确定目标，不读写会话元数据。
    async fn initial_target(
        &self,
        session_id: &str,
        explicit: Option<&str>,
        in_memory: bool,
    ) -> Result<(String, bool), PermissionError> {
        if let Some(target) = explicit {
            return Ok((target.to_owned(), !in_memory));
        }
        if in_memory {
            if let Some(mode) = self.initial_mode(session_id)? {
                return Ok((mode, false));
            }
            return Ok((self.read_default_mode().await, false));
        }
        if let Some(store) = &self.store
            && let Some(mode) = store.load_permission_mode(session_id).await?
        {
            return Ok((mode, false));
        }
        if let Some(mode) = self.initial_mode(session_id)? {
            return Ok((mode, true));
        }
        Ok((self.read_default_mode().await, true))
    }

    async fn initialize(
        &self,
        session_id: &str,
        explicit: Option<String>,
    ) -> Result<SessionSnapshot, PermissionError> {
        let in_memory = self.is_in_memory(session_id)?;
        let (target, mut save_needed) = self
            .initial_target(session_id, explicit.as_deref(), in_memory)
            .await?;
        let prepared = self.prepare(session_id, None, &target).await;
        let next = match prepared {
            Ok(next) => next,
            Err(_) if explicit.is_none() && target != DEFAULT_MODE_ID => {
                // 保存的模式当前不可用：回退 default，并把回退结果保存。
                agent_telemetry::event!(
                    Error,
                    "permission_mode_unavailable_fell_back_to_default",
                    session_id = &session_id,
                );
                tracing::error!(
                    target: crate::LOG_TARGET,
                    session_id,
                    mode_id = crate::diagnostic_id(&target),
                    "permission_mode_unavailable_fell_back_to_default"
                );
                save_needed = !in_memory;
                self.prepare(session_id, None, DEFAULT_MODE_ID).await?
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
        session_id: &str,
        old: &SessionSnapshot,
        target: &str,
    ) -> Result<SessionSnapshot, PermissionError> {
        if old.binding.mode_id == target {
            return Ok(old.clone());
        }
        let next = self.prepare(session_id, Some(old), target).await?;
        // 先保存，保存失败时内存里的模式不变。
        self.persist_mode(&next).await?;
        self.commit(next, Some(old.revision))
    }

    // 带版本检查和命令回执的切换：相同命令重复提交返回第一次的结果，不同内容返回冲突。
    async fn select(
        &self,
        session_id: &str,
        expected: u64,
        target: &str,
        command: &str,
    ) -> Result<SessionSnapshot, PermissionError> {
        let _write = self.write.lock().await;
        let old = {
            let data = self.lock()?;
            if let Some((revision, mode, applied)) = data
                .receipts
                .get(&(session_id.to_owned(), command.to_owned()))
            {
                return Self::replay(revision, mode, applied, expected, target);
            }
            let old = data
                .sessions
                .get(session_id)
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
            let mut next = self.prepare(session_id, Some(&old), target).await?;
            next.revision = old.revision.checked_add(1).ok_or_else(|| {
                PermissionError::StoreFailure("session revision exhausted".into())
            })?;
            next
        };
        // 先在不改动内存的情况下检查回执和版本，再保存；保存成功后才更新内存。
        {
            let data = self.lock()?;
            if let Some((revision, mode, applied)) = data
                .receipts
                .get(&(session_id.to_owned(), command.to_owned()))
            {
                return Self::replay(revision, mode, applied, expected, target);
            }
            if data.sessions.get(session_id).map(|s| s.revision) != Some(expected) {
                return Err(PermissionError::StateConflict);
            }
        }
        // 保存失败时内存不变、不发通知，调用方看到失败就是没有切换。
        self.persist_mode(&next).await?;
        {
            let mut data = self.lock()?;
            // 保存期间版本可能被其他操作改掉，提交前再检查一次。
            if data.sessions.get(session_id).map(|s| s.revision) != Some(expected) {
                return Err(PermissionError::StateConflict);
            }
            data.sessions.insert(session_id.to_owned(), next.clone());
            data.receipts.insert(
                (session_id.to_owned(), command.to_owned()),
                (expected, target.to_owned(), next.clone()),
            );
        }
        self.notify_mode_changed(&next);
        Ok(next)
    }

    // 相同命令重复提交时返回第一次切换后的状态；同一标识但内容不同返回冲突。
    fn replay(
        revision: &u64,
        mode: &str,
        applied: &SessionSnapshot,
        expected: u64,
        target: &str,
    ) -> Result<SessionSnapshot, PermissionError> {
        if *revision == expected && mode == target {
            Ok(applied.clone())
        } else {
            Err(PermissionError::IdempotencyConflict)
        }
    }
}

impl ManageSessionPermissionMode for SessionPermissionMode {
    fn set_session_permission_mode(
        &self,
        command: ModeSelection,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            Self::validate_session_id(&command.session_id)?;
            let target = Self::validate_target(command.mode)?;
            if let Some(guard) = command.guard {
                if guard.command_key.trim().is_empty() {
                    return Err(PermissionError::InvalidRequest(
                        "empty selection command".into(),
                    ));
                }
                // 带版本检查的切换在写入锁内读取并提交记录。
                return self
                    .select(
                        &command.session_id,
                        guard.expected_revision,
                        &target,
                        guard.command_key.trim(),
                    )
                    .await;
            }
            let _write = self.write.lock().await;
            let current = self.lock()?.sessions.get(&command.session_id).cloned();
            match current {
                Some(old) => self.switch(&command.session_id, &old, &target).await,
                // 还没有记录时按目标模式建立记录，版本号仍从 0 开始。
                // 会话从未被指定过模式时，这是首次建立记录，不算切换，不发事件。
                // 会话此前被明确指定过模式（保存在会话元数据，或创建会话时指定）而目标模式
                // 与之不同时，这是一次真正的切换：建立记录之后发出模式变化事件。
                None => {
                    let before = self.explicit_mode(&command.session_id).await?;
                    let next = self.initialize(&command.session_id, Some(target)).await?;
                    if before.is_some_and(|before| before != next.binding.mode_id) {
                        self.notify_mode_changed(&next);
                    }
                    Ok(next)
                }
            }
        })
    }

    fn get_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        // 首次建立记录时向会话模块查询工作目录，查询不到时使用默认工作目录。
        Box::pin(async move {
            Self::validate_session_id(&session_id)?;
            let _write = self.write.lock().await;
            if let Some(old) = self.lock()?.sessions.get(&session_id).cloned() {
                return Ok(old);
            }
            self.initialize(&session_id, None).await
        })
    }

    fn restore_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            Self::validate_session_id(&session_id)?;
            let _write = self.write.lock().await;
            let existing = self.lock()?.sessions.get(&session_id).cloned();
            let current = match existing {
                Some(old) => old,
                None => self.initialize(&session_id, None).await?,
            };
            if current.binding.mode_id != PLAN_MODE_ID {
                return Ok(current);
            }
            let target = current
                .pre_plan_mode
                .as_ref()
                .map(|binding| binding.mode_id.clone())
                .unwrap_or_else(|| DEFAULT_MODE_ID.to_owned());
            self.switch(&session_id, &current, &target).await
        })
    }

    fn remove_session_permission_modes(&self, session_id: String) -> PermissionFuture<'_, ()> {
        Box::pin(async move {
            let _write = self.write.lock().await;
            let mut data = self.lock()?;
            data.sessions.remove(&session_id);
            data.receipts
                .retain(|(owner, _), _| owner.as_str() != session_id.as_str());
            data.initial_modes.remove(&session_id);
            data.in_memory_sessions.remove(&session_id);
            Ok(())
        })
    }
}
