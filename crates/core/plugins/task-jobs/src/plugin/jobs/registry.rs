//! 注册表主体：准入、登记、结算、停止与读取。

use super::{
    archive::{Archive, ArchiveEntry, StoredTerminal, ToolCall},
    events::{TaskNotificationProperties, TaskProgressProperties, TaskStartedProperties},
    output::OutputFile,
    record::JobRecord,
};
use core_contracts::{CancellationToken, SessionId};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use task_jobs_contracts::TaskJobs as _;
use task_jobs_contracts::{
    JobEvent, JobEventType, JobId, JobLaunch, JobSpec, JobStatus, JobView, JobsError,
    LaunchContext, ProcessRegistration, ProgressReport, ReadOptions, ReadResult, RecoveryAttempt,
    RecoveryCandidate, RecoveryErrorType, RecoveryReport, StopCause, StopResult, Terminal,
    Termination,
};
use tokio::sync::oneshot;

/// 进程内注册表。所有状态由一把互斥锁保护，登记与门控计数在同一临界区内完成。
pub struct TaskJobsRegistry {
    state: Arc<Shared>,
}

/// 注册表的自持有部分：派发的等待任务在插件退役后仍可能到达，经它提交结算。
pub(super) struct Shared {
    jobs: Mutex<Jobs>,
    config: task_jobs_contracts::TaskJobsConfig,
    events: task_jobs_contracts::JobEvents,
    subagent_counts: Mutex<HashMap<SessionId, usize>>,
    archive: Archive,
    /// 退役后关闭准入：旧服务副本不能再启动任务。
    accepting: AtomicBool,
}

#[derive(Default)]
struct Jobs {
    by_id: HashMap<JobId, Arc<JobRecord>>,
    by_owner: HashMap<SessionId, Vec<JobId>>,
}

impl Jobs {
    fn remove(&mut self, id: &JobId) -> Option<Arc<JobRecord>> {
        let record = self.by_id.remove(id)?;
        if let Some(ids) = self.by_owner.get_mut(&record.spec().owner) {
            ids.retain(|candidate| candidate != id);
            if ids.is_empty() {
                self.by_owner.remove(&record.spec().owner);
            }
        }
        Some(record)
    }
}

impl TaskJobsRegistry {
    pub fn new(
        config: task_jobs_contracts::TaskJobsConfig,
        events: task_jobs_contracts::JobEvents,
    ) -> Self {
        let archive_root = config.archive_root.clone();
        Self {
            state: Arc::new(Shared {
                jobs: Mutex::new(Jobs::default()),
                config,
                events,
                subagent_counts: Mutex::new(HashMap::new()),
                archive: Archive::new(archive_root),
                accepting: AtomicBool::new(true),
            }),
        }
    }

    /// 共享句柄：供进程等待任务提交结算，不延长插件注册之外的生命周期语义。
    pub(super) fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.state)
    }

    /// 插件退役或宿主关停时终止全部任务并清空登记。
    pub fn shutdown(&self) {
        // 准入与快照在同一临界区内完成：之后到达的 start 被拒绝，不会落入未被停止的区间。
        let ids: Vec<JobId> = {
            let mut jobs = self
                .state
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.state.accepting.store(false, Ordering::Release);
            std::mem::take(&mut jobs.by_owner)
                .into_values()
                .flatten()
                .filter(|id| {
                    jobs.by_id
                        .get(id)
                        .is_some_and(|record| !record.status().is_terminal())
                })
                .collect()
        };
        for id in ids {
            let _ = self.stop(&id, StopCause::System);
        }
        let mut jobs = self
            .state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        jobs.by_id.clear();
        jobs.by_owner.clear();
        jobs.by_owner.shrink_to_fit();
    }

    /// 把归档条目投影为候选：进程退出时未结算的按进程崩溃处理，已正常完成的不列入。
    fn candidate(entry: &ArchiveEntry) -> Option<RecoveryCandidate> {
        let (error_type, api_error, recommended, summary) = match entry.terminal {
            None => (
                RecoveryErrorType::ProcessCrashed,
                false,
                true,
                "task was running when the process exited".to_owned(),
            ),
            Some(StoredTerminal::Interrupted(kind)) => (
                kind,
                matches!(
                    kind,
                    RecoveryErrorType::RateLimit | RecoveryErrorType::ApiError
                ),
                matches!(kind, RecoveryErrorType::RateLimit),
                entry.summary.clone().unwrap_or_default(),
            ),
            Some(StoredTerminal::Completed | StoredTerminal::Failed) => return None,
        };
        let mut summary = summary;
        if summary.trim().is_empty() {
            summary = format!("{} was interrupted", entry.label);
        }
        Some(RecoveryCandidate {
            agent_id: entry.id.as_str().to_owned(),
            task_id: entry.id.clone(),
            api_error,
            error_type,
            recommended,
            summary,
        })
    }

    /// 扫描运行归档，返回会话内仍在保留期内的候选；过期归档顺手撤销。
    fn scan_candidates(&self, owner: &SessionId) -> Vec<RecoveryCandidate> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0);
        let grace = self.state.config.recovery_grace_period.as_millis() as i64;
        let mut candidates = Vec::new();
        // 仍在运行的任务不是恢复候选：它们的归档只是登记时写入的运行记录。
        let active: std::collections::HashSet<JobId> = self
            .state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .by_id
            .values()
            .filter(|record| !record.status().is_terminal())
            .map(|record| record.id().clone())
            .collect();
        for entry in self.state.archive.load_all() {
            if entry.owner != owner.as_str() || active.contains(&entry.id) {
                continue;
            }
            if now.saturating_sub(entry.started_at) > grace {
                self.state.archive.remove(&entry.id);
                continue;
            }
            if let Some(candidate) = Self::candidate(&entry) {
                candidates.push(candidate);
            }
        }
        candidates.sort_by(|a, b| a.task_id.as_str().cmp(b.task_id.as_str()));
        candidates
    }

    fn validate(spec: &JobSpec) -> Result<(), JobsError> {
        if spec.label.trim().is_empty() {
            return Err(JobsError::InvalidSpec);
        }
        match spec.termination {
            Termination::CancelClosure if spec.cancel.is_none() => Err(JobsError::InvalidSpec),
            _ => Ok(()),
        }
    }

    fn create_output(&self, id: &JobId, spec: &JobSpec) -> Result<Option<OutputFile>, JobsError> {
        if matches!(spec.output, task_jobs_contracts::OutputMode::None) {
            return Ok(None);
        }
        std::fs::create_dir_all(&self.state.config.output_root)
            .map_err(|_| JobsError::OutputUnavailable)?;
        let path = self
            .state
            .config
            .output_root
            .join(format!("{}.log", id.as_str()));
        let limit = spec.output_limit.unwrap_or(self.state.config.output_limit);
        OutputFile::create(path, limit).map(Some)
    }

    /// 分配编号：类型前缀加随机串。前缀取展示名首个单词，冲突重试。
    fn allocate_id(jobs: &Jobs, label: &str) -> JobId {
        let prefix = label
            .split_whitespace()
            .next()
            .unwrap_or("task")
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        let prefix = if prefix.is_empty() {
            "task".to_owned()
        } else {
            prefix
        };
        let mut nonce = [0_u8; 8];
        loop {
            let _ = getrandom::fill(&mut nonce);
            let id = JobId::from_parts(&prefix, &hex::encode(nonce));
            if !jobs.by_id.contains_key(&id) {
                return id;
            }
        }
    }

    fn live_count(jobs: &Jobs, owner: &SessionId) -> usize {
        jobs.by_owner
            .get(owner)
            .map(|ids| {
                ids.iter()
                    .filter(|id| {
                        jobs.by_id
                            .get(*id)
                            .is_some_and(|record| !record.status().is_terminal())
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    fn lookup(&self, id: &JobId) -> Result<Arc<JobRecord>, JobsError> {
        self.state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .by_id
            .get(id)
            .cloned()
            .ok_or_else(|| JobsError::NotFound(id.clone()))
    }

    /// 发起进程树终止；发起失败时撤销停止请求，后续 stop 可以重试。
    /// 启动进程监督：句柄登记与 start 返回两处都可能是首次触发，
    /// `supervised` 保证只启动一次；没有句柄时留待登记时再启动。
    fn supervise(shared: Arc<Shared>, record: &Arc<JobRecord>) {
        if record
            .process
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_none()
        {
            return;
        }
        if record
            .supervised
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let supervised = record.clone();
        tokio::spawn(async move {
            let handle = supervised
                .process
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let Some(handle) = handle else {
                return;
            };
            let outcome = handle.wait().await;
            let status = match outcome {
                Ok(Some(code)) if code != 0 => JobStatus::Failed,
                Ok(_) => JobStatus::Completed,
                Err(_) => JobStatus::Failed,
            };
            let stopping = supervised.is_stopping();
            shared.settle(
                &supervised,
                if stopping {
                    JobStatus::Terminated
                } else {
                    status
                },
                None,
                stopping.then(|| supervised.stop_cause()),
            );
        });
    }

    fn terminate_process(
        shared: Arc<Shared>,
        record: &Arc<JobRecord>,
        handle: Arc<dyn task_jobs_contracts::ProcessRange>,
        cause: StopCause,
    ) {
        let stopping = record.clone();
        let grace = shared.config.termination_grace;
        tokio::spawn(async move {
            if handle.terminate().await.is_err() {
                // 终止没有发起成功：撤销停止请求，后续 stop 可以重试。
                stopping.abort_stop();
                return;
            }
            let _ = tokio::time::timeout(grace, await_settled(&stopping)).await;
            if !stopping.status().is_terminal() {
                shared.settle(&stopping, JobStatus::Terminated, None, Some(cause));
            }
        });
    }
    fn view(record: &JobRecord) -> JobView {
        let output = record
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let summary = record
            .summary
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let finished_at = match record.finished_at.load(Ordering::Acquire) {
            0 => None,
            value => Some(value),
        };
        JobView {
            id: record.id().clone(),
            kind: record.spec().kind.clone(),
            label: record.spec().label.clone(),
            owner: record.spec().owner.clone(),
            status: record.status(),
            tool_call: record.spec().tool_call.clone(),
            output_file: output.as_ref().map(|file| file.path().to_path_buf()),
            truncated: output.as_ref().is_some_and(|file| file.truncated()),
            started_at: record.started_at,
            finished_at,
            summary,
        }
    }
}

/// 共享状态上的结算与事件发布。
impl Shared {
    fn emit(&self, event_type: JobEventType, record: &JobRecord, properties: serde_json::Value) {
        (self.events)(JobEvent {
            event_type,
            session_id: record.spec().owner.clone(),
            parent_session_id: record.spec().parent_session_id.clone(),
            task_id: record.id().clone(),
            properties,
        });
    }

    fn emit_started(&self, record: &JobRecord) {
        let tool_call = record.spec().tool_call.clone();
        let payload = TaskStartedProperties {
            task_id: record.id().as_str().to_owned(),
            session_id: record.spec().owner.as_str().to_owned(),
            agent_type: tool_call.as_ref().and_then(|call| call.agent_type.clone()),
            description: record.spec().label.clone(),
            tool_use_id: tool_call.as_ref().map(|call| call.tool_use_id.clone()),
            task_type: tool_call.as_ref().and_then(|call| call.task_type.clone()),
            workflow_name: tool_call
                .as_ref()
                .and_then(|call| call.workflow_name.clone()),
            prompt: tool_call.as_ref().and_then(|call| call.prompt.clone()),
            run_id: tool_call.as_ref().and_then(|call| call.run_id.clone()),
            turn_id: record
                .spec()
                .owning_turn
                .as_ref()
                .map(|id| id.as_str().to_owned()),
            parent_agent_id: None,
        };
        self.emit(
            JobEventType::Started,
            record,
            serde_json::to_value(&payload).unwrap_or_default(),
        );
    }

    /// 子代理计数递减；归零返回 true，由调用方补发 `task.subagent_idle`。
    fn release_subagent(&self, owner: &SessionId) -> bool {
        let mut counts = self
            .subagent_counts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(count) = counts.get_mut(owner) else {
            return false;
        };
        *count = count.saturating_sub(1);
        if *count > 0 {
            return false;
        }
        counts.remove(owner);
        true
    }

    /// 发布子代理空闲通知。宿主以空任务编号识别空闲事件，与 settle 里的普通通知区分。
    fn notify_idle(&self, record: &JobRecord) {
        (self.events)(JobEvent {
            event_type: JobEventType::Notification,
            session_id: record.spec().owner.clone(),
            parent_session_id: record.spec().parent_session_id.clone(),
            task_id: JobId::new(""),
            properties: serde_json::json!({
                "kind": "subagent_idle",
                "runningSubagents": 0,
            }),
        });
    }

    /// 结算首个终态；迟到结果丢弃。返回是否由本次调用提交终态。
    fn settle(
        &self,
        record: &Arc<JobRecord>,
        status: JobStatus,
        summary: Option<String>,
        cause: Option<StopCause>,
    ) -> bool {
        if !record.settle(status, summary) {
            return false;
        }
        // 会话已清理的记录不再有读取方，结算后回收输出文件。
        if record.take_output_release() {
            let path = record
                .output
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .map(|file| file.path().to_path_buf());
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
        }
        // 正常到达的终态不再是恢复候选，直接撤销归档；只有可重试错误才保留归档供恢复入口扫描。
        match status {
            JobStatus::Failed if record.interrupted_kind().is_some() => {
                let kind = record.interrupted_kind().unwrap();
                self.archive.write(&archive_entry(
                    record,
                    Some(StoredTerminal::Interrupted(kind)),
                ));
            }
            _ => self.archive.remove(record.id()),
        }
        if record.spec().counts_as_subagent && self.release_subagent(&record.spec().owner) {
            self.notify_idle(record);
        }
        let status_word = match status {
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
            JobStatus::Terminated => "stopped",
            _ => return true,
        };
        let output = record
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let tool_call = record.spec().tool_call.clone();
        let summary = record
            .summary
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .unwrap_or_default();
        let payload = TaskNotificationProperties {
            session_id: record.spec().owner.as_str().to_owned(),
            task_id: record.id().as_str().to_owned(),
            agent_type: tool_call.as_ref().and_then(|call| call.agent_type.clone()),
            tool_use_id: tool_call.as_ref().map(|call| call.tool_use_id.clone()),
            status: status_word.to_owned(),
            output_file: output
                .as_ref()
                .map(|file| file.path().to_string_lossy().into_owned())
                .unwrap_or_default(),
            summary,
            usage: None,
            foreground: None,
            cancelled: (status == JobStatus::Terminated && cause == Some(StopCause::User))
                .then_some(true),
        };
        drop(output);
        self.emit(
            JobEventType::Notification,
            record,
            serde_json::to_value(&payload).unwrap_or_default(),
        );
        true
    }
}

/// 由登记记录生成归档条目。
fn archive_entry(record: &JobRecord, terminal: Option<StoredTerminal>) -> ArchiveEntry {
    let output = record
        .output
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    ArchiveEntry {
        id: record.id().clone(),
        kind: record.spec().kind.clone(),
        label: record.spec().label.clone(),
        owner: record.spec().owner.as_str().to_owned(),
        parent_session_id: record
            .spec()
            .parent_session_id
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        tool_call: record.spec().tool_call.as_ref().map(|call| ToolCall {
            tool_use_id: call.tool_use_id.clone(),
            agent_type: call.agent_type.clone(),
            task_type: call.task_type.clone(),
            workflow_name: call.workflow_name.clone(),
            prompt: call.prompt.clone(),
            run_id: call.run_id.clone(),
        }),
        terminal,
        summary: record
            .summary
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone(),
        output_file: output.as_ref().map(|file| file.path().to_path_buf()),
        truncated: output.as_ref().is_some_and(|file| file.truncated()),
        started_at: record.started_at,
    }
}

impl task_jobs_contracts::TaskJobs for TaskJobsRegistry {
    /// 登记并启动。准入在启动之前完成：返回即表示记录已提交、启动成功。
    fn start(&self, spec: JobSpec, launch: JobLaunch<'_>) -> Result<JobId, JobsError> {
        Self::validate(&spec)?;
        let mut jobs = self
            .state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !self.state.accepting.load(Ordering::Acquire) {
            return Err(JobsError::Unavailable);
        }
        if Self::live_count(&jobs, &spec.owner) >= self.state.config.max_running_per_session {
            return Err(JobsError::QuotaExceeded);
        }
        let id = Self::allocate_id(&jobs, &spec.label);
        let output = self.create_output(&id, &spec)?;
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let record = Arc::new(JobRecord::new(
            id.clone(),
            spec,
            JobStatus::Running,
            output,
            done_tx,
        ));
        let registration = {
            let shared = self.shared();
            let record = record.clone();
            ProcessRegistration::new(move |handle| {
                let _ = record
                    .process
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(handle.clone());
                // 取消可能先于句柄登记到达：那时没有句柄可以终止，停止请求被保留到现在。
                if record.is_stopping() {
                    Self::terminate_process(
                        Arc::clone(&shared),
                        &record,
                        handle,
                        record.stop_cause(),
                    );
                }
                Self::supervise(Arc::clone(&shared), &record);
            })
        };
        // 归档先于发布：取消若在 launch 之后立即到达，settle 才能撤销这份归档，
        // 不会把已取消的任务留作进程崩溃候选。
        self.state.archive.write(&archive_entry(&record, None));
        jobs.by_id.insert(id.clone(), record.clone());
        jobs.by_owner
            .entry(record.spec().owner.clone())
            .or_default()
            .push(id.clone());
        drop(jobs);
        let cancellation = CancellationToken::new();
        if let Err(error) = launch(LaunchContext {
            output_path: record
                .output
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .map(|file| file.path().to_path_buf()),
            cancellation: cancellation.clone(),
            process: registration,
        }) {
            // 启动失败：撤销发布，释放等待方；记录不再对外可见。
            let mut jobs = self
                .state
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            jobs.remove(&id);
            drop(jobs);
            record.settle(JobStatus::Terminated, None);
            self.state.archive.remove(&id);
            return Err(error);
        }
        if record.spec().counts_as_subagent {
            *self
                .state
                .subagent_counts
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .entry(record.spec().owner.clone())
                .or_default() += 1;
        }
        self.state.emit_started(&record);
        Self::supervise(self.shared(), &record);
        let _done_rx = done_rx;
        Ok(id)
    }

    fn promote(&self, id: &JobId) -> Result<(), JobsError> {
        let record = self.lookup(id)?;
        let mut status = record
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *status == JobStatus::Foreground {
            *status = JobStatus::Running;
            drop(status);
            record.status_waiters.send_replace(JobStatus::Running);
            self.state.emit_started(&record);
        }
        Ok(())
    }

    fn append(&self, id: &JobId, chunk: &[u8]) -> Result<u64, JobsError> {
        let record = self.lookup(id)?;
        let mut output = record
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(file) = output.as_mut() else {
            return Err(JobsError::OutputUnavailable);
        };
        let limit_hit = file.append(chunk)?;
        let _ = limit_hit;
        Ok(file.path().metadata().map(|meta| meta.len()).unwrap_or(0))
    }

    fn report_progress(&self, id: &JobId, progress: ProgressReport) {
        let Ok(record) = self.lookup(id) else {
            return;
        };
        if record.status().is_terminal() {
            return;
        }
        let payload = TaskProgressProperties {
            session_id: record.spec().owner.as_str().to_owned(),
            task_id: record.id().as_str().to_owned(),
            agent_type: record
                .spec()
                .tool_call
                .as_ref()
                .and_then(|call| call.agent_type.clone()),
            tool_use_id: record
                .spec()
                .tool_call
                .as_ref()
                .map(|call| call.tool_use_id.clone()),
            description: progress.description.clone().unwrap_or_default(),
            last_tool_name: progress.last_tool_name,
            summary: progress.summary,
            usage: progress.usage.map(|usage| {
                serde_json::json!({
                    "total_tokens": usage.total_tokens,
                    "tool_uses": usage.tool_uses,
                    "duration_ms": usage.duration_ms,
                })
            }),
        };
        self.state.emit(
            JobEventType::Progress,
            &record,
            serde_json::to_value(&payload).unwrap_or_default(),
        );
    }

    fn finish(&self, id: &JobId, status: Terminal, summary: Option<String>) {
        let Ok(record) = self.lookup(id) else {
            return;
        };
        if let Terminal::Interrupted(kind) = status {
            record.set_interrupted(kind);
        }
        let status = match status {
            Terminal::Completed => JobStatus::Completed,
            Terminal::Failed | Terminal::Interrupted(_) => JobStatus::Failed,
        };
        if record.status() == JobStatus::Foreground {
            if record.settle(status, summary) {
                self.state
                    .jobs
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(id);
            }
            return;
        }
        self.state.settle(&record, status, summary, None);
    }

    fn read(&self, id: &JobId, options: ReadOptions) -> Result<ReadResult, JobsError> {
        let record = self.lookup(id)?;
        let output = record
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(file) = output.as_ref() else {
            return Err(JobsError::OutputUnavailable);
        };
        let (bytes, next, truncated) = file.read(options.offset, options.limit)?;
        Ok(ReadResult {
            status: record.status(),
            output: bytes,
            next_offset: next,
            truncated,
            output_file: Some(file.path().to_path_buf()),
        })
    }

    fn stop(&self, id: &JobId, cause: StopCause) -> Result<StopResult, JobsError> {
        let record = self.lookup(id)?;
        if record.status().is_terminal() {
            return Ok(StopResult::AlreadyTerminal(record.status()));
        }
        if record.spec().termination == Termination::Unsupported {
            return Err(JobsError::UnsupportedType(id.clone()));
        }
        if !record.request_stop() {
            return Ok(StopResult::AlreadyStopping);
        }
        record.set_stop_cause(cause);
        match record.spec().termination {
            Termination::CancelClosure => {
                if let Some(cancel) = record.spec().cancel.clone() {
                    cancel(cause);
                }
                self.state
                    .settle(&record, JobStatus::Terminated, None, Some(cause));
            }
            Termination::ProcessTree => {
                let handle = record
                    .process
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                if let Some(handle) = handle {
                    Self::terminate_process(self.shared(), &record, handle, cause);
                }
                // 句柄尚未登记：保留停止请求，登记回调会立即终止进程；
                // 启动失败则由启动路径结算，不会留下无主的运行中记录。
            }
            Termination::Unsupported => {}
        }
        Ok(StopResult::Requested)
    }

    fn list(&self, owner: &SessionId) -> Vec<JobView> {
        let jobs = self
            .state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(ids) = jobs.by_owner.get(owner) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| jobs.by_id.get(id))
            .filter(|record| record.status().is_listed())
            .map(|record| Self::view(record))
            .collect()
    }

    fn get(&self, id: &JobId) -> Option<JobView> {
        self.state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .by_id
            .get(id)
            .filter(|record| record.status().is_listed())
            .map(|record| Self::view(record))
    }

    fn list_all(&self) -> Vec<JobView> {
        self.state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .by_id
            .values()
            .filter(|record| record.status().is_listed())
            .map(|record| Self::view(record))
            .collect()
    }

    fn cleanup_session(&self, owner: &SessionId) {
        let ids: Vec<JobId> = {
            let jobs = self
                .state
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            jobs.by_owner.get(owner).cloned().unwrap_or_default()
        };
        for entry in self.state.archive.load_all() {
            if entry.owner == owner.as_str() {
                self.state.archive.remove(&entry.id);
            }
        }
        for id in &ids {
            let _ = self.stop(id, StopCause::System);
        }
        self.state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .by_owner
            .remove(owner);
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(record) = self
                .state
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&id)
            {
                removed.push(record);
            }
        }
        // 会话结束后不再有读取方：已结算的记录直接回收输出文件；
        // 仍在异步停止的记录先打标记，由结算路径在到达终态后回收。
        for record in removed {
            if record.status().is_terminal() {
                let path = record
                    .output
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .as_ref()
                    .map(|file| file.path().to_path_buf());
                if let Some(path) = path {
                    let _ = std::fs::remove_file(path);
                }
            } else {
                record.mark_output_release();
            }
        }
    }

    fn list_recovery_candidates(&self, _owner: &SessionId) -> Vec<RecoveryCandidate> {
        self.scan_candidates(_owner)
    }

    fn execute_recovery(
        &self,
        owner: &SessionId,
        ids: Vec<JobId>,
    ) -> Result<RecoveryReport, JobsError> {
        let candidates = self.scan_candidates(owner);
        let mut report = RecoveryReport::default();
        for id in ids {
            let Some(entry) = candidates
                .iter()
                .find(|candidate| candidate.task_id == id)
                .cloned()
            else {
                report.rejected.push(id.as_str().to_owned());
                continue;
            };
            let Some(archived) = self
                .state
                .archive
                .load_all()
                .into_iter()
                .find(|archived| archived.id == id)
            else {
                report.rejected.push(id.as_str().to_owned());
                continue;
            };
            // 复用原编号重建可读记录：崩溃时 Running 的按 Failed 入册，输出文件挂回。
            let output = if archived
                .output_file
                .as_ref()
                .is_some_and(|path| path.is_file())
            {
                super::output::OutputFile::attach(
                    archived.output_file.clone().unwrap_or_default(),
                    self.state.config.output_limit,
                    archived.truncated,
                )
            } else {
                None
            };
            let (done_tx, _done_rx) = tokio::sync::oneshot::channel::<()>();
            let record = std::sync::Arc::new(JobRecord::new(
                id.clone(),
                restored_spec(&archived),
                JobStatus::Failed,
                output,
                done_tx,
            ));
            record.settle(JobStatus::Failed, Some(entry.summary.clone()));
            let mut jobs = self
                .state
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // 扫描与提交之间任务可能已被重新登记；活动记录优先，不用失败记录覆盖它。
            if jobs
                .by_id
                .get(&id)
                .is_some_and(|record| !record.status().is_terminal())
            {
                drop(jobs);
                report.rejected.push(id.as_str().to_owned());
                continue;
            }
            jobs.by_id.insert(id.clone(), record.clone());
            jobs.by_owner
                .entry(owner.clone())
                .or_default()
                .push(id.clone());
            drop(jobs);
            self.state.emit_started(&record);
            self.state.emit(
                JobEventType::Notification,
                &record,
                serde_json::json!({
                    "status": "failed",
                    "summary": entry.summary,
                    "output_file": archived.output_file.as_ref().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default(),
                    "recovered": true,
                }),
            );
            self.state.archive.remove(&id);
            report.attempts.push(RecoveryAttempt {
                agent_id: entry.agent_id,
                recovered: true,
                task_id: id,
                error_type: entry.error_type,
                output_file: archived.output_file,
                error: None,
            });
        }
        Ok(report)
    }
}

/// 由归档重建登记规格：不携带取消闭包，恢复后的记录只读、不可再次停止。
fn restored_spec(entry: &ArchiveEntry) -> JobSpec {
    JobSpec {
        kind: entry.kind.clone(),
        label: entry.label.clone(),
        owner: SessionId::new(entry.owner.clone()),
        parent_session_id: entry
            .parent_session_id
            .as_ref()
            .map(|id| SessionId::new(id.clone())),
        owning_turn: None,
        tool_call: entry
            .tool_call
            .as_ref()
            .map(|call| task_jobs_contracts::ToolCallRef {
                tool_use_id: call.tool_use_id.clone(),
                task_type: call.task_type.clone(),
                agent_type: call.agent_type.clone(),
                workflow_name: call.workflow_name.clone(),
                prompt: call.prompt.clone(),
                run_id: call.run_id.clone(),
            }),
        termination: Termination::Unsupported,
        cancel: None,
        output: task_jobs_contracts::OutputMode::None,
        output_limit: None,
        liveness: Default::default(),
        counts_as_subagent: false,
    }
}

async fn await_settled(record: &JobRecord) {
    let mut receiver = record.watch();
    let _ = receiver.wait_for(|status| status.is_terminal()).await;
}
