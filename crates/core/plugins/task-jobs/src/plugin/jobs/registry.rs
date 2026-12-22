//! 注册表主体：准入、登记、结算、停止与读取。

use super::{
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
};
use task_jobs_contracts::TaskEventRouting;
use task_jobs_contracts::TaskJobs as _;
use task_jobs_contracts::{
    JobEvent, JobEventType, JobId, JobLaunch, JobSpec, JobStatus, JobView, JobsError,
    LaunchContext, ProcessRegistration, ProgressReport, ReadOptions, ReadResult, StopCause,
    StopResult, Terminal, Termination,
};
use tokio::sync::oneshot;

/// 后台任务诊断事件的统一日志 target；宿主按它把日志写入 Agent Runtime 的滚动文件。
const LOG_TARGET: &str = "codeagent_background_jobs";

/// 日志用的错误类别。只返回稳定的类别名，不带错误原文：原文可能含任务标识之外的细节。
fn error_type(error: &JobsError) -> &'static str {
    match error {
        JobsError::NotFound(_) => "not_found",
        JobsError::InvalidSpec => "invalid_spec",
        JobsError::QuotaExceeded => "quota_exceeded",
        JobsError::OutputUnavailable => "output_unavailable",
        JobsError::UnsupportedType(_) => "unsupported_type",
        JobsError::Unavailable => "unavailable",
    }
}

/// 进程内注册表。所有状态由一把互斥锁保护，登记与门控计数在同一临界区内完成。
pub struct TaskJobsRegistry {
    state: Arc<Shared>,
}

/// 注册表的自持有部分：派发的等待任务在插件退役后仍可能到达，经它提交结算。
pub(super) struct Shared {
    jobs: Mutex<Jobs>,
    activity: std::sync::OnceLock<JobActivity>,
    config: task_jobs_contracts::TaskJobsConfig,
    events: task_jobs_contracts::JobEvents,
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

/// 宿主按作业的实际生命周期保活。会话清理可以先摘掉索引，不能提前释放在途结算。
#[derive(Clone, Default)]
pub struct JobActivity(Arc<Activity>);

type Admission = dyn Fn(&SessionId) -> Option<Box<dyn Send + Sync>> + Send + Sync;

#[derive(Default)]
struct Activity {
    current: Mutex<std::sync::Weak<Shared>>,
    protect: Mutex<Option<Arc<Admission>>>,
    live: std::sync::atomic::AtomicUsize,
}

pub(super) struct JobLease {
    activity: JobActivity,
    session: Option<Box<dyn Send + Sync>>,
}

impl Drop for JobLease {
    fn drop(&mut self) {
        drop(self.session.take());
        self.activity.0.live.fetch_sub(1, Ordering::AcqRel);
    }
}

impl JobActivity {
    pub(super) fn bind(&self, registry: &TaskJobsRegistry) {
        registry.state.activity.get_or_init(|| self.clone());
        *self.0.current.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&registry.state);
    }

    /// 在输出文件创建和派发之前获取会话租约。归档已独占时，拒绝本次派发。
    pub fn protect_sessions(
        &self,
        acquire: impl Fn(&SessionId) -> Option<Box<dyn Send + Sync>> + Send + Sync + 'static,
    ) {
        *self.0.protect.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(acquire));
    }

    fn acquire(&self, owner: &SessionId) -> Result<JobLease, JobsError> {
        let acquire = self
            .0
            .protect
            .lock()
            .map_err(|_| JobsError::Unavailable)?
            .clone();
        let session = acquire
            .map(|f| f(owner).ok_or(JobsError::Unavailable))
            .transpose()?;
        self.0.live.fetch_add(1, Ordering::AcqRel);
        Ok(JobLease {
            activity: self.clone(),
            session,
        })
    }

    pub fn live_count(&self) -> Option<usize> {
        let _registry = self.0.current.lock().ok()?.upgrade()?;
        Some(self.0.live.load(Ordering::Acquire))
    }
}

impl TaskJobsRegistry {
    pub fn new(
        config: task_jobs_contracts::TaskJobsConfig,
        events: task_jobs_contracts::JobEvents,
    ) -> Self {
        Self {
            state: Arc::new(Shared {
                jobs: Mutex::new(Jobs::default()),
                activity: Default::default(),
                config,
                events,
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

    fn validate(spec: &JobSpec) -> Result<(), JobsError> {
        if spec.label.trim().is_empty() {
            return Err(JobsError::InvalidSpec);
        }
        // 生产方指定的编号会用作输出文件名：形态不合法时拒绝登记，不做改写。
        if spec.task_id.as_ref().is_some_and(|id| !id.is_valid()) {
            return Err(JobsError::InvalidSpec);
        }
        if spec.validate_attributes().is_err() {
            return Err(JobsError::InvalidSpec);
        }
        match spec.termination {
            Termination::CancelClosure if spec.cancel.is_none() => Err(JobsError::InvalidSpec),
            _ => Ok(()),
        }
    }

    /// 注册表拥有的键与工具自定义属性的并集；自定义属性不得覆盖前者。
    fn properties(
        record: &JobRecord,
        attributes: serde_json::Map<String, serde_json::Value>,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut merged = record.spec().attributes.clone();
        merged.extend(attributes);
        merged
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
        // 终止宽限期届满时可先向客户端结算，但进程可能仍在写。监督者持有同一租约直到 wait 返回。
        let lease = record
            .lease
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        tokio::spawn(async move {
            let _lease = lease;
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
            acknowledged: event_type == JobEventType::Notification && record.acknowledged(),
        });
    }

    fn emit_started(&self, record: &JobRecord) {
        let tool_call = record.spec().tool_call.clone();
        let tool_attributes = tool_call
            .as_ref()
            .map(|call| call.attributes.clone())
            .unwrap_or_default();
        let payload = TaskStartedProperties {
            task_id: record.id().as_str().to_owned(),
            session_id: record.spec().owner.as_str().to_owned(),
            description: record.spec().label.clone(),
            tool_use_id: tool_call.as_ref().map(|call| call.tool_use_id.clone()),
            task_type: tool_call.as_ref().and_then(|call| call.task_type.clone()),
            turn_id: tool_call
                .as_ref()
                .and_then(|call| call.turn_id.as_ref())
                .map(|id| id.as_str().to_owned()),
            is_resume: record.spec().is_resume.then_some(true),
            attributes: TaskJobsRegistry::properties(record, tool_attributes),
            routing: Self::routing(record),
        };
        self.emit(
            JobEventType::Started,
            record,
            serde_json::to_value(&payload).unwrap_or_default(),
        );
    }

    /// 结算首个终态；迟到结果丢弃。返回是否由本次调用提交终态。
    fn settle(
        &self,
        record: &Arc<JobRecord>,
        status: JobStatus,
        summary: Option<String>,
        cause: Option<StopCause>,
    ) -> bool {
        // 结算前的形态：前台任务经 `promote` 转为后台后，通知不再带前台标记。
        let was_foreground = record.status() == JobStatus::Foreground;
        if !record.settle(status, summary) {
            return false;
        }
        // 首个终态独占租约，直到输出与终态通知全部处理完成。
        let _lease = record
            .lease
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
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
        let status_word = match status {
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
            JobStatus::Terminated => "stopped",
            _ => return true,
        };
        let stop_cause = match cause {
            Some(StopCause::User) => "user",
            Some(StopCause::System) => "system",
            None => "none",
        };
        if status == JobStatus::Completed {
            agent_telemetry::event!(
                Debug,
                "background_task_settled",
                session_id = record.spec().owner.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                task_id = record.id().as_str(),
                session_id = record.spec().owner.as_str(),
                status = status_word,
                "background_task_settled"
            );
        } else {
            agent_telemetry::event!(
                Warn,
                "background_task_settled",
                session_id = record.spec().owner.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                task_id = record.id().as_str(),
                session_id = record.spec().owner.as_str(),
                status = status_word,
                stop_cause,
                "background_task_settled"
            );
        }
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
            .unwrap_or_else(|| fallback_summary(&record.spec().label, status_word));
        let usage = record.settle_usage();
        let tool_attributes = tool_call
            .as_ref()
            .map(|call| call.attributes.clone())
            .unwrap_or_default();
        let payload = TaskNotificationProperties {
            session_id: record.spec().owner.as_str().to_owned(),
            task_id: record.id().as_str().to_owned(),
            tool_use_id: tool_call.as_ref().map(|call| call.tool_use_id.clone()),
            status: status_word.to_owned(),
            output_file: output
                .as_ref()
                .map(|file| file.path().to_string_lossy().into_owned())
                .unwrap_or_default(),
            summary,
            usage: Some(usage_json(&usage)),
            foreground: Some(was_foreground),
            cancelled: (status == JobStatus::Terminated && cause == Some(StopCause::User))
                .then_some(true),
            // 同一任务被反复唤醒时每次结算各是一条记录：带上结算时刻，宿主据此为每一次结算
            // 派生各自的投递键，而不是把它们压成同一次事件。
            settled_at_ms: Some(record.finished_at_ms()),
            attributes: TaskJobsRegistry::properties(record, tool_attributes),
            routing: Self::routing(record),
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

impl Shared {
    /// 事件属性上附带的归属与投递提示。
    fn routing(record: &JobRecord) -> TaskEventRouting {
        TaskEventRouting {
            parent_session_id: record
                .spec()
                .parent_session_id
                .as_ref()
                .map(|id| id.as_str().to_owned()),
            acknowledged: record.acknowledged(),
        }
    }
}

/// 进程类任务没有生产方摘要时，用标签与终态生成一行兜底说明。
fn fallback_summary(label: &str, status_word: &str) -> String {
    let first_line = label.lines().next().unwrap_or("").trim();
    let mut text: String = first_line.chars().take(200).collect();
    text.push(' ');
    text.push_str(status_word);
    text
}

fn usage_json(usage: &task_jobs_contracts::Usage) -> serde_json::Value {
    serde_json::json!({
        "total_tokens": usage.total_tokens,
        "tool_uses": usage.tool_uses,
        "duration_ms": usage.duration_ms,
    })
}

impl task_jobs_contracts::TaskJobs for TaskJobsRegistry {
    /// 登记并启动。准入在启动之前完成：返回即表示记录已提交、启动成功。
    fn start(&self, spec: JobSpec, launch: JobLaunch<'_>) -> Result<JobId, JobsError> {
        Self::validate(&spec)?;
        if !self.state.config.enabled {
            return Err(JobsError::Unavailable);
        }
        let mut jobs = self
            .state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !self.state.config.enabled || !self.state.accepting.load(Ordering::Acquire) {
            return Err(JobsError::Unavailable);
        }
        if Self::live_count(&jobs, &spec.owner) >= self.state.config.max_running_per_session {
            return Err(JobsError::QuotaExceeded);
        }
        // 生产方指定编号时沿用该编号；同一编号同时只允许一条在册记录：
        // - 在册记录仍在运行（含前台与停止中）：那一轮还没收场，拒绝登记，不静默改写；
        // - 在册记录已终态：视为同一标识上的**新一轮**，移除旧记录后按原编号重新登记。这一
        //   事实只有登记簿能认定，因此 `is_resume` 在这里置真，生产方无需（也不能）声明；
        //   输出文件按登记簿既有语义重建，内容因此属于新一轮。
        let mut spec = spec;
        let id = match spec.task_id.clone() {
            Some(id) => match jobs.by_id.get(&id) {
                Some(record) if !record.status().is_terminal() => {
                    return Err(JobsError::InvalidSpec);
                }
                Some(_) => {
                    jobs.remove(&id);
                    spec.is_resume = true;
                    id
                }
                None => id,
            },
            None => Self::allocate_id(&jobs, &spec.label),
        };
        let lease = self
            .state
            .activity
            .get()
            .map(|activity| activity.acquire(&spec.owner))
            .transpose()?;
        let output = self.create_output(&id, &spec)?;
        let (done_tx, done_rx) = oneshot::channel::<()>();
        // 前台与后台任务在登记、可见性与事件上一致；前台形态只表示它尚未转为后台。
        let initial_status = if spec.foreground {
            JobStatus::Foreground
        } else {
            JobStatus::Running
        };
        let record = Arc::new(JobRecord::new(
            id.clone(),
            spec,
            initial_status,
            output,
            done_tx,
            lease.map(Arc::new),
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
            agent_telemetry::event!(
                Warn,
                "background_task_start_failed",
                session_id = record.spec().owner.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                task_id = id.as_str(),
                session_id = record.spec().owner.as_str(),
                "error.type" = error_type(&error),
                "background_task_start_failed"
            );
            // 启动失败：撤销发布，释放等待方；记录不再对外可见。
            let mut jobs = self
                .state
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            jobs.remove(&id);
            drop(jobs);
            if record.settle(JobStatus::Terminated, None) {
                record
                    .lease
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
            }
            return Err(error);
        }
        self.state.emit_started(&record);
        Self::supervise(self.shared(), &record);
        agent_telemetry::event!(
            Debug,
            "background_task_started",
            session_id = record.spec().owner.as_str(),
        );
        tracing::debug!(
            target: LOG_TARGET,
            task_id = id.as_str(),
            session_id = record.spec().owner.as_str(),
            "background_task_started"
        );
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
            // 转后台只改形态：登记时已经发过 `task.started`，这里不重复发。
            record.status_waiters.send_replace(JobStatus::Running);
            agent_telemetry::event!(
                Debug,
                "background_task_promoted",
                session_id = record.spec().owner.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                task_id = id.as_str(),
                session_id = record.spec().owner.as_str(),
                "background_task_promoted"
            );
        }
        Ok(())
    }

    /// 读取方已收集终态：完成事件仍对外发布，但不再作为新输入投递给模型。
    fn acknowledge(&self, id: &JobId) -> bool {
        self.lookup(id)
            .map(|record| record.acknowledge())
            .unwrap_or(false)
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
        if let Err(error) = progress.validate_attributes() {
            // The rejection text names the offending attribute key, which is
            // supplied by the tool; log the category only.
            agent_telemetry::event!(
                Warn,
                "task_progress_rejected",
                session_id = record.spec().owner.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                task_id = record.id().as_str(),
                session_id = record.spec().owner.as_str(),
                "error.type" = "invalid_attributes",
                "task_progress_rejected"
            );
            return;
        }
        let tool_call = record.spec().tool_call.clone();
        let payload = TaskProgressProperties {
            session_id: record.spec().owner.as_str().to_owned(),
            task_id: record.id().as_str().to_owned(),
            tool_use_id: tool_call.as_ref().map(|call| call.tool_use_id.clone()),
            description: progress.description.clone().unwrap_or_default(),
            last_tool_name: progress.last_tool_name,
            summary: progress.summary,
            usage: progress.usage.map(|usage| {
                record.record_usage(usage.clone());
                usage_json(&usage)
            }),
            // 进度以本次上报为准；登记时的属性只在 started 与 notification 上带出。
            attributes: progress.attributes,
            routing: Shared::routing(&record),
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
        let status = match status {
            Terminal::Completed => JobStatus::Completed,
            Terminal::Failed | Terminal::Interrupted => JobStatus::Failed,
        };
        // 前台形态的任务结束同样对外通知，但带 `foreground` 标记：结果已由调用方同步拿到，
        // 运行时不应再把它作为新输入投递。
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
        let stop_cause = match cause {
            StopCause::User => "user",
            StopCause::System => "system",
        };
        agent_telemetry::event!(
            Info,
            "background_task_stop_requested",
            session_id = record.spec().owner.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            task_id = id.as_str(),
            session_id = record.spec().owner.as_str(),
            stop_cause,
            "background_task_stop_requested"
        );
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
            .map(|record| Self::view(record))
    }

    fn list_all(&self) -> Vec<JobView> {
        self.state
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .by_id
            .values()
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
        if !ids.is_empty() {
            agent_telemetry::event!(
                Info,
                "background_session_cleaned",
                session_id = owner.as_str(),
            );
            tracing::info!(
                target: LOG_TARGET,
                session_id = owner.as_str(),
                task_count = ids.len(),
                "background_session_cleaned"
            );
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
}

async fn await_settled(record: &JobRecord) {
    let mut receiver = record.watch();
    let _ = receiver.wait_for(|status| status.is_terminal()).await;
}
