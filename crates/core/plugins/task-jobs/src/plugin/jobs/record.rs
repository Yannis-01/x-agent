//! 注册表记录与状态迁移。

use core_contracts::SessionId;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use task_jobs_contracts::{
    JobId, JobSpec, JobStatus, JobView, ProgressReport, StopCause, StopResult, Terminal,
};
use tokio::sync::{oneshot, watch};

/// 一个登记在册的任务。
pub struct JobRecord {
    id: JobId,
    spec: JobSpec,
    pub(super) status: Mutex<JobStatus>,
    pub(super) status_waiters: watch::Sender<JobStatus>,
    pub(super) process: Mutex<Option<Arc<dyn task_jobs_contracts::ProcessRange>>>,
    pub(super) output: Mutex<Option<super::output::OutputFile>>,
    /// 首个结算已提交；之后的终态结果丢弃。
    pub(super) settled: AtomicBool,
    /// 用户取消或系统清理已受理；之后的自然完成按终止结算，不再发完成通知。
    pub(super) stop_requested: AtomicBool,
    /// 所属会话已被清理；记录结算后由结算路径回收输出文件。
    release_output: AtomicBool,
    /// 首个停止请求的原因；进程在句柄登记后才被终止时据此结算。
    stop_cause: Mutex<Option<StopCause>>,
    pub(super) started_at: i64,
    pub(super) finished_at: AtomicI64,
    /// 因可重试错误结算时记录的原因；其余终态为空。
    pub(super) summary: Mutex<Option<String>>,
    /// 最后一次进度上报的用量；结算时并入完成通知。
    pub(super) usage: Mutex<Option<task_jobs_contracts::Usage>>,
    /// 读取方已把终态交给模型；完成通知不再作为新输入投递。
    acknowledged: AtomicBool,
    /// 结算提交后关闭，供阻塞读取与等待方释放。
    pub(super) done: Mutex<Option<oneshot::Sender<()>>>,
    /// 进程监督任务已启动；句柄登记与 start 返回两处都可能是首次触发。
    pub(super) supervised: AtomicBool,
}

/// 注册表对外发布的 Cordis 服务。
#[derive(Clone)]
pub struct TaskJobsService(Arc<dyn task_jobs_contracts::TaskJobs>);

impl TaskJobsService {
    pub fn new(registry: Arc<dyn task_jobs_contracts::TaskJobs>) -> Self {
        Self(registry)
    }

    pub fn registry(&self) -> &Arc<dyn task_jobs_contracts::TaskJobs> {
        &self.0
    }
}

impl cordis_plugin_sdk::Service for TaskJobsService {
    const NAME: &'static str = "codeagent.execution.task-jobs";
}

impl task_jobs_contracts::TaskJobs for TaskJobsService {
    fn start(
        &self,
        spec: JobSpec,
        launch: task_jobs_contracts::JobLaunch<'_>,
    ) -> Result<JobId, task_jobs_contracts::JobsError> {
        self.0.start(spec, launch)
    }
    fn promote(&self, id: &JobId) -> Result<(), task_jobs_contracts::JobsError> {
        self.0.promote(id)
    }
    fn append(&self, id: &JobId, chunk: &[u8]) -> Result<u64, task_jobs_contracts::JobsError> {
        self.0.append(id, chunk)
    }
    fn report_progress(&self, id: &JobId, progress: ProgressReport) {
        self.0.report_progress(id, progress)
    }
    fn finish(&self, id: &JobId, status: Terminal, summary: Option<String>) {
        self.0.finish(id, status, summary)
    }
    fn acknowledge(&self, id: &JobId) -> bool {
        self.0.acknowledge(id)
    }
    fn read(
        &self,
        id: &JobId,
        options: task_jobs_contracts::ReadOptions,
    ) -> Result<task_jobs_contracts::ReadResult, task_jobs_contracts::JobsError> {
        self.0.read(id, options)
    }
    fn stop(
        &self,
        id: &JobId,
        cause: StopCause,
    ) -> Result<StopResult, task_jobs_contracts::JobsError> {
        self.0.stop(id, cause)
    }
    fn list(&self, owner: &SessionId) -> Vec<JobView> {
        self.0.list(owner)
    }
    fn list_all(&self) -> Vec<JobView> {
        self.0.list_all()
    }
    fn get(&self, id: &JobId) -> Option<JobView> {
        self.0.get(id)
    }
    fn cleanup_session(&self, owner: &SessionId) {
        self.0.cleanup_session(owner)
    }
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

impl JobRecord {
    pub(super) fn new(
        id: JobId,
        spec: JobSpec,
        status: JobStatus,
        output: Option<super::output::OutputFile>,
        done: oneshot::Sender<()>,
    ) -> Self {
        let (status_tx, _) = watch::channel(status);
        Self {
            id,
            spec,
            status: Mutex::new(status),
            status_waiters: status_tx,
            process: Mutex::new(None),
            output: Mutex::new(output),
            settled: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            release_output: AtomicBool::new(false),
            stop_cause: Mutex::new(None),
            started_at: now_ms(),
            finished_at: AtomicI64::new(0),
            summary: Mutex::new(None),
            usage: Mutex::new(None),
            acknowledged: AtomicBool::new(false),
            done: Mutex::new(Some(done)),
            supervised: AtomicBool::new(false),
        }
    }

    pub(super) fn id(&self) -> &JobId {
        &self.id
    }
    pub(super) fn spec(&self) -> &JobSpec {
        &self.spec
    }
    pub(super) fn status(&self) -> JobStatus {
        *self
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
    pub(super) fn watch(&self) -> watch::Receiver<JobStatus> {
        self.status_waiters.subscribe()
    }

    /// 写入首个终态并释放等待方；迟到结果返回 false。
    pub(super) fn settle(&self, next: JobStatus, summary: Option<String>) -> bool {
        if self.settled.swap(true, Ordering::AcqRel) {
            return false;
        }
        {
            let mut status = self
                .status
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *status = next;
        }
        self.finished_at.store(now_ms(), Ordering::Release);
        if summary.is_some() {
            *self
                .summary
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = summary;
        }
        let _ = self.status_waiters.send_replace(next);
        if let Some(done) = self
            .done
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = done.send(());
        }
        true
    }

    /// 登记读取方已收集结果，或读取方自己发起了终止；返回 true 表示本次调用首次登记成功。
    /// 未结算的任务同样生效：之后的完成事件带 `acknowledged`，运行时不再投递。
    pub(super) fn acknowledge(&self) -> bool {
        !self.acknowledged.swap(true, Ordering::AcqRel)
    }

    /// 读取方是否已收集终态。
    pub(super) fn acknowledged(&self) -> bool {
        self.acknowledged.load(Ordering::Acquire)
    }

    /// 保存最后一次进度用量。
    pub(super) fn record_usage(&self, usage: task_jobs_contracts::Usage) {
        *self.usage.lock().unwrap_or_else(|error| error.into_inner()) = Some(usage);
    }

    /// 结算时并入通知的用量：有上报取上报值，否则只带运行时长。
    pub(super) fn settle_usage(&self) -> task_jobs_contracts::Usage {
        match self
            .usage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            Some(usage) => usage,
            None => task_jobs_contracts::Usage {
                duration_ms: self
                    .finished_at
                    .load(Ordering::Acquire)
                    .saturating_sub(self.started_at)
                    .max(0) as u64,
                ..Default::default()
            },
        }
    }

    /// 请求停止：返回 true 表示本次调用负责发起终止。
    pub(super) fn request_stop(&self) -> bool {
        !self.stop_requested.swap(true, Ordering::AcqRel)
    }

    /// 记录首个停止请求的原因。
    pub(super) fn set_stop_cause(&self, cause: StopCause) {
        let mut stored = self
            .stop_cause
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        stored.get_or_insert(cause);
    }

    /// 首个停止请求的原因；仅在有停止请求时有意义。
    pub(super) fn stop_cause(&self) -> StopCause {
        self.stop_cause
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .unwrap_or(StopCause::System)
    }

    /// 终止未能发起（例如进程句柄已失效）：撤销停止请求，让后续调用可以重试。
    /// 已结算的记录不回退。
    pub(super) fn abort_stop(&self) {
        if self.settled.load(Ordering::Acquire) {
            return;
        }
        self.stop_requested.store(false, Ordering::Release);
    }

    /// 会话已结束：记录到达终态时回收输出文件。
    pub(super) fn mark_output_release(&self) {
        self.release_output.store(true, Ordering::Release);
    }

    /// 结算路径是否应回收输出文件；只在到达终态后调用。
    pub(super) fn take_output_release(&self) -> bool {
        self.release_output.swap(false, Ordering::AcqRel)
    }

    /// 是否已请求停止但尚未结算。
    pub(super) fn is_stopping(&self) -> bool {
        self.stop_requested.load(Ordering::Acquire) && !self.settled.load(Ordering::Acquire)
    }
}
