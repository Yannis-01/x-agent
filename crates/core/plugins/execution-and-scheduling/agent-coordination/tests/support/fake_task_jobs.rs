//! 任务注册表（`task_jobs_contracts::TaskJobs`）的脚本化替身。
//!
//! 适配器只做**翻译**：端口的一次调用对应登记簿的一次调用，入参逐字段映射、结果逐个分支投影。
//! 因此替身回答两类问题，且两类都必须能被用例独立布置：
//!
//! - **入参**：每次 `start`/`append`/`report_progress`/`finish`/`stop` 的完整入参都按调用顺序
//!   记下来，用例据此断言映射没有丢字段、执行顺序没有颠倒；
//! - **结果**：`start`/`append`/`stop` 的失败或特殊结果按**方法各自排队**（每个方法一条
//!   先进先出队列），因此错误矩阵可以逐条布置、互不串扰。
//!
//! 只有端口真正使用的五个方法有实现；其余方法 `unreachable!`——被调用即说明适配器越过了端口
//! 的形状，这种回归应当在第一个用例上炸出来，而不是返回一个看起来合理的空值。
//!
//! 同一份替身被两处使用：`tests/unit/ports/task_jobs/tests.rs`（经 `#[path]` 挂进 lib 测试目标，
//! 直接驱动适配器）与 `tests/plugin.rs`（经 [`super`] 挂成 Cordis 服务槽，验证装配选的是适配器）。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use core_contracts::{CancellationToken, SessionId};
use task_jobs_contracts::{
    JobId, JobLaunch, JobSpec, JobView, JobsError, LaunchContext, ProcessRegistration,
    ProgressReport, ReadOptions, ReadResult, StopCause, StopResult, TaskJobs, Terminal,
};

/// 默认输出位置：相对路径，用例不该依赖本机的绝对路径。
const DEFAULT_OUTPUT_PATH: &str = "out.log";

/// 替身记录的一次有序调用。
///
/// 除各方法自己的入参队列外，所有会改变任务台账或输出的调用都按**实际到达顺序**追加到同一条
/// 日志里。只比较“追加了几次、结算了几次”抓不到顺序错误（例如先结算后写摘要），这条日志可以：
/// 用例直接断言 `[Append, Finish]`，顺序反了就会失败。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskJobsCall {
    /// 一次受理成功的登记。
    Start(JobId),
    /// 一次成功写入的输出追加。
    Append(JobId),
    /// 一次进度上报。
    Progress(JobId),
    /// 一次终态结算。
    Finish(JobId, Terminal),
    /// 一次终止请求。
    Stop(JobId, StopCause),
}

/// 内存任务注册表替身：记录入参、按脚本回答。
///
/// 克隆只复制共享状态的 `Arc`：装配方与服务槽拿到的是同一份记录，用例留一份句柄即可断言。
#[derive(Clone)]
pub struct FakeTaskJobs {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<FakeTaskJobsState>,
}

/// 替身的共享状态。
struct FakeTaskJobsState {
    /// `start` 的脚本化失败，按先进先出取用；为空表示正常受理。
    start_errors: Mutex<VecDeque<JobsError>>,
    /// `append` 的脚本化失败，按先进先出取用；为空表示正常写入。
    append_errors: Mutex<VecDeque<JobsError>>,
    /// `stop` 的脚本化结果，按先进先出取用；为空表示 `StopResult::Requested`。
    stop_results: Mutex<VecDeque<Result<StopResult, JobsError>>>,
    /// 启动闭包拿到的输出位置；默认 [`DEFAULT_OUTPUT_PATH`]。
    output_path: Mutex<Option<PathBuf>>,
    /// `start` 被调用的次数，含被脚本化拒绝的尝试。
    start_attempts: AtomicUsize,
    /// 已受理的登记上下文，按受理顺序。
    specs: Mutex<Vec<JobSpec>>,
    /// 已记录的进度上报，按上报顺序。
    progress: Mutex<Vec<(JobId, ProgressReport)>>,
    /// 已写入的输出版本，按写入顺序。
    appends: Mutex<Vec<(JobId, Vec<u8>)>>,
    /// 已结算的终态，按结算顺序。
    finishes: Mutex<Vec<(JobId, Terminal, Option<String>)>>,
    /// 已请求的终止，按请求顺序。
    stops: Mutex<Vec<(JobId, StopCause)>>,
    /// 所有调用的有序日志：跨方法的顺序断言用它（例如“先追加摘要、再结算”）。
    calls: Mutex<Vec<TaskJobsCall>>,
    /// 下一个任务编号的序号：`task-1`、`task-2`……
    next_sequence: AtomicUsize,
}

impl Default for FakeTaskJobs {
    /// 与 [`FakeTaskJobs::new`] 相同：正常受理、带默认输出位置。
    fn default() -> Self {
        Self::new()
    }
}

impl FakeTaskJobs {
    /// 构造一个正常受理登记、带默认输出位置的替身。
    pub fn new() -> Self {
        Self {
            state: Arc::new(FakeTaskJobsState {
                start_errors: Mutex::new(VecDeque::new()),
                append_errors: Mutex::new(VecDeque::new()),
                stop_results: Mutex::new(VecDeque::new()),
                output_path: Mutex::new(Some(PathBuf::from(DEFAULT_OUTPUT_PATH))),
                start_attempts: AtomicUsize::new(0),
                specs: Mutex::new(Vec::new()),
                progress: Mutex::new(Vec::new()),
                appends: Mutex::new(Vec::new()),
                finishes: Mutex::new(Vec::new()),
                stops: Mutex::new(Vec::new()),
                calls: Mutex::new(Vec::new()),
                next_sequence: AtomicUsize::new(0),
            }),
        }
    }

    /// 脚本化下一次 `start` 返回给定错误；每次布置只生效一次。
    pub fn script_start_error(&self, error: JobsError) {
        self.state.start_errors.lock().unwrap().push_back(error);
    }

    /// 脚本化下一次 `append` 返回给定错误；每次布置只生效一次。
    pub fn script_append_error(&self, error: JobsError) {
        self.state.append_errors.lock().unwrap().push_back(error);
    }

    /// 脚本化下一次 `stop` 的结果；每次布置只生效一次。
    pub fn script_stop(&self, result: Result<StopResult, JobsError>) {
        self.state.stop_results.lock().unwrap().push_back(result);
    }

    /// 脚本化启动闭包拿到的输出位置。
    ///
    /// `None` 模拟 `OutputMode::None` 之类的登记（登记簿不预创建输出文件），回执因此不带输出位置。
    pub fn script_output_path(&self, path: Option<PathBuf>) {
        *self.state.output_path.lock().unwrap() = path;
    }

    /// `start` 被调用的次数，含被脚本化拒绝的尝试。
    pub fn start_attempts(&self) -> usize {
        self.state.start_attempts.load(Ordering::SeqCst)
    }

    /// 已受理的登记上下文，按受理顺序。
    pub fn started_specs(&self) -> Vec<JobSpec> {
        self.state.specs.lock().unwrap().clone()
    }

    /// 已记录的进度上报，按上报顺序。
    pub fn progress_reports(&self) -> Vec<(JobId, ProgressReport)> {
        self.state.progress.lock().unwrap().clone()
    }

    /// 已写入的输出版本，按写入顺序。
    pub fn appends(&self) -> Vec<(JobId, Vec<u8>)> {
        self.state.appends.lock().unwrap().clone()
    }

    /// 已结算的终态，按结算顺序。
    pub fn finishes(&self) -> Vec<(JobId, Terminal, Option<String>)> {
        self.state.finishes.lock().unwrap().clone()
    }

    /// 已请求的终止，按请求顺序。
    pub fn stop_calls(&self) -> Vec<(JobId, StopCause)> {
        self.state.stops.lock().unwrap().clone()
    }

    /// 所有调用的有序日志，按实际到达顺序。
    pub fn calls(&self) -> Vec<TaskJobsCall> {
        self.state.calls.lock().unwrap().clone()
    }
}

impl TaskJobs for FakeTaskJobs {
    /// 记录登记上下文并调用启动闭包；脚本化的失败在调用闭包之前返回。
    ///
    /// 编号按受理顺序分配（`task-1`、`task-2`……），用例据此断言回执把编号原样带回端口。
    fn start(&self, spec: JobSpec, launch: JobLaunch<'_>) -> Result<JobId, JobsError> {
        self.state.start_attempts.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.state.start_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        let id = self.state.next_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let id = JobId::new(format!("task-{id}"));
        let output_path = self.state.output_path.lock().unwrap().clone();
        launch(LaunchContext {
            output_path,
            cancellation: CancellationToken::new(),
            // 端口登记的是生产方驱动的任务：没有进程句柄交还注册表。
            process: ProcessRegistration::new(|_| {}),
        })?;
        self.state.specs.lock().unwrap().push(spec);
        self.state
            .calls
            .lock()
            .unwrap()
            .push(TaskJobsCall::Start(id.clone()));
        Ok(id)
    }

    /// 前台转后台不在端口的形状里：被调用即说明适配器越过了映射表。
    fn promote(&self, _id: &JobId) -> Result<(), JobsError> {
        unreachable!("the task runtime port never promotes a foreground job")
    }

    /// 记录一次输出追加；脚本化的失败在记录之前返回。
    fn append(&self, id: &JobId, chunk: &[u8]) -> Result<u64, JobsError> {
        if let Some(error) = self.state.append_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        self.state
            .appends
            .lock()
            .unwrap()
            .push((id.clone(), chunk.to_vec()));
        self.state
            .calls
            .lock()
            .unwrap()
            .push(TaskJobsCall::Append(id.clone()));
        Ok(chunk.len() as u64)
    }

    /// 记录一次进度上报；注册表的 `report_progress` 没有返回值，因此没有可脚本化的结果。
    fn report_progress(&self, id: &JobId, progress: ProgressReport) {
        self.state
            .progress
            .lock()
            .unwrap()
            .push((id.clone(), progress));
        self.state
            .calls
            .lock()
            .unwrap()
            .push(TaskJobsCall::Progress(id.clone()));
    }

    /// 记录一次终态结算；注册表的 `finish` 没有返回值，因此没有可脚本化的结果。
    fn finish(&self, id: &JobId, status: Terminal, summary: Option<String>) {
        self.state
            .finishes
            .lock()
            .unwrap()
            .push((id.clone(), status, summary));
        self.state
            .calls
            .lock()
            .unwrap()
            .push(TaskJobsCall::Finish(id.clone(), status));
    }

    /// 确认终态不在端口的形状里：被调用即说明适配器越过了映射表。
    fn acknowledge(&self, _id: &JobId) -> bool {
        unreachable!("the task runtime port never acknowledges task results")
    }

    /// 读取任务输出不在端口的形状里：被调用即说明适配器越过了映射表。
    fn read(&self, _id: &JobId, _options: ReadOptions) -> Result<ReadResult, JobsError> {
        unreachable!("the task runtime port never reads task output")
    }

    /// 记录一次终止请求并按脚本回答；没有脚本时视为本次调用受理了终止。
    fn stop(&self, id: &JobId, cause: StopCause) -> Result<StopResult, JobsError> {
        self.state.stops.lock().unwrap().push((id.clone(), cause));
        self.state
            .calls
            .lock()
            .unwrap()
            .push(TaskJobsCall::Stop(id.clone(), cause));
        match self.state.stop_results.lock().unwrap().pop_front() {
            Some(result) => result,
            None => Ok(StopResult::Requested),
        }
    }

    /// 按会话列出任务不在端口的形状里：被调用即说明适配器越过了映射表。
    fn list(&self, _owner: &SessionId) -> Vec<JobView> {
        unreachable!("the task runtime port never lists tasks")
    }

    /// 列出全部任务不在端口的形状里：被调用即说明适配器越过了映射表。
    fn list_all(&self) -> Vec<JobView> {
        unreachable!("the task runtime port never lists tasks")
    }

    /// 按编号取任务视图不在端口的形状里：被调用即说明适配器越过了映射表。
    fn get(&self, _id: &JobId) -> Option<JobView> {
        unreachable!("the task runtime port never reads a task view")
    }

    /// 按会话清理不在端口的形状里：被调用即说明适配器越过了映射表。
    fn cleanup_session(&self, _owner: &SessionId) {
        unreachable!("the task runtime port never cleans a session up")
    }
}
