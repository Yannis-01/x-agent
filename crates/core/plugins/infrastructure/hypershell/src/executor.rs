//! `SubprocessExecutor` 的 hypershell 实现：SubprocessSpec → job.run 映射。
//!
//! 语义映射与已知缺口（P1 讨论焦点）：
//!  * program/args → argv（program 必须绝对路径，先经 resolve_executable）
//!  * cwd → 已注册 policy 的 workspace 内路径
//!  * env → job.run env；SubprocessEnvironment 的 None=删除环境键，
//!    沙箱默认环境面已剥离，None 条目直接丢弃（差异点，评审时确认）
//!  * capture 限制 → max_output_bytes（Linux 具备 per-stream
//!    stdout_max/stderr_max，待 features 协商后启用）
//!  * cancellation → job.kill；termination_grace 传导为 kill 后等待窗口
//!  * wait/terminate 幂等；job.done 的 cleanup 回执含进程树回收证据
//!  * TODO(P1 缺口 1): CapturedStream 要求“截断保留尾部 + total_bytes”，
//!    需核对 hypershell 截断语义，必要时 hypershell 侧加 tail 保留
//!  * TODO(P1 缺口 2): merge_output=true 时 stderr 拼接在 stdout 之后，
//!    不保证 provider-observed ordering（tool-shell 当前使用该字段）
//!  * TODO(P1 缺口 3): stdin 协议上限 1 MiB vs
//!    BytesIgnoringClosedInput 的部分写入语义

use crate::{daemon::HypershellDaemon, protocol::Request};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use subprocess_contracts::{
    CapturedStream, SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessFuture,
    SubprocessHandle, SubprocessOutcome, SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};

const PROTOCOL_STDIN_LIMIT: usize = 1024 * 1024;

#[derive(Clone)]
pub struct HypershellExecutor {
    daemon: Arc<HypershellDaemon>,
    /// job.wait 的单次轮询上限（协议规定 0..=1000ms）。
    poll_timeout_ms: u64,
}

impl HypershellExecutor {
    pub fn new(daemon: Arc<HypershellDaemon>, poll_timeout_ms: u64) -> Self {
        Self {
            daemon,
            poll_timeout_ms: poll_timeout_ms.clamp(0, 1000),
        }
    }

    fn encode_stdin(stdin: &SubprocessStdin) -> Result<Option<String>, SubprocessError> {
        use base64::Engine;
        match stdin {
            SubprocessStdin::Ignore => Ok(None),
            SubprocessStdin::Bytes(bytes) | SubprocessStdin::BytesIgnoringClosedInput(bytes) => {
                if bytes.len() > PROTOCOL_STDIN_LIMIT {
                    // TODO(P1 缺口 3): 超限策略需评审（拒绝 vs 其他方案）。
                    return Err(SubprocessError::InvalidSpec {
                        detail: "stdin exceeds the 1 MiB hypershell protocol limit".into(),
                    });
                }
                Ok(Some(
                    base64::engine::general_purpose::STANDARD.encode(bytes),
                ))
            }
        }
    }

    fn encode_env(env: &SubprocessEnvironment) -> Option<BTreeMap<String, String>> {
        let mut mapped = BTreeMap::new();
        for (key, value) in env {
            // None = 删除环境键：沙箱默认环境面已剥离，仅保留显式值。
            if let Some(value) = value
                && let (Some(key), Some(value)) = (key.to_str(), value.to_str())
            {
                mapped.insert(key.to_owned(), value.to_owned());
            }
        }
        (!mapped.is_empty()).then_some(mapped)
    }
}

impl SubprocessExecutor for HypershellExecutor {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        Box::pin(async move {
            // 解析留在宿主侧：沙箱只收绝对路径 argv。
            let direct = PathBuf::from(command);
            if direct.is_absolute() {
                return Ok(direct);
            }
            let search = env
                .iter()
                .find(|(key, _)| key.as_encoded_bytes() == b"PATH")
                .and_then(|(_, value)| value.clone())
                .or_else(|| std::env::var_os("PATH"))
                .unwrap_or_default();
            std::env::split_paths(&search)
                .filter(|directory| directory.is_absolute())
                .map(|directory| directory.join(command))
                .find(|candidate| candidate.is_file())
                .ok_or(SubprocessError::ExecutableNotFound {
                    command: command.to_string_lossy().into_owned(),
                })
        })
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        spec.validate()?;
        let session = self.daemon.session().clone();
        Ok(self.spawn_in(session, spec, None)? as Arc<dyn SubprocessHandle>)
    }
}

impl HypershellExecutor {
    /// 在指定的策略会话里提交任务，并按 `restrictions` 收紧文件系统范围。
    pub fn spawn_in(
        &self,
        session: crate::daemon::PolicySession,
        spec: SubprocessSpec,
        restrictions: Option<crate::protocol::JobRestrictions>,
    ) -> Result<Arc<JobHandle>, SubprocessError> {
        let argv = encode_argv(&spec)?;
        let cwd = utf8(&spec.cwd, "cwd")?;
        let stdin = Self::encode_stdin(&spec.stdin)?;
        let env = Self::encode_env(&spec.env);
        let max_output_bytes = capture_budget(&spec)?;

        let handle = Arc::new(JobHandle {
            daemon: Arc::clone(&self.daemon),
            poll_timeout_ms: self.poll_timeout_ms,
            merge_output: spec.merge_output,
            restrictions,
            summary: Mutex::new(None),
            state: Mutex::new(JobState::Submitting),
            advanced: tokio::sync::Notify::new(),
        });
        // job.run 提交后台任务化：spawn() 立即返回句柄，
        // 与本地 provider 的 spawn 语义一致。提交完成或失败时通知等待方。
        let submitting = Arc::clone(&handle);
        tokio::spawn(async move {
            let outcome = submitting
                .submit(
                    session,
                    argv,
                    cwd,
                    env,
                    stdin,
                    max_output_bytes,
                    submitting.restrictions.clone(),
                )
                .await;
            match outcome {
                Ok(job_id) => {
                    submitting.set_state(|state| {
                        *state = JobState::Running { job_id };
                    });
                }
                Err(error) => {
                    submitting.set_state(|state| {
                        *state = JobState::Failed(error);
                    });
                }
            }
            submitting.advanced.notify_waiters();
        });
        Ok(handle)
    }
}

fn encode_argv(spec: &SubprocessSpec) -> Result<Vec<String>, SubprocessError> {
    let mut argv = vec![utf8(&spec.program, "program path")?];
    for argument in &spec.args {
        argv.push(utf8(&argument, "argument")?);
    }
    Ok(argv)
}

fn utf8(value: &impl AsRef<std::path::Path>, what: &str) -> Result<String, SubprocessError> {
    value
        .as_ref()
        .to_str()
        .map(str::to_owned)
        .ok_or(SubprocessError::InvalidSpec {
            detail: format!("{what} must be UTF-8 for the hypershell protocol"),
        })
}

/// 输出捕获预算。File 直落盘模式在 hypershell 协议中暂无对应能力：
/// TODO(P1 缺口 5) 候选方案 (a) 有界捕获后 provider 落盘（受 1 MiB 协议
/// 上限约束，且违背 File 模式“无界输出不过父进程”的设计初衷）；
/// (b) hypershell 侧增加输出直写宿主文件的能力。决策前 fail-closed，
/// 避免 File 语义静默漂移。
fn capture_budget(spec: &SubprocessSpec) -> Result<Option<u64>, SubprocessError> {
    let mut budget = 0usize;
    for mode in [&spec.stdout, &spec.stderr] {
        match mode {
            SubprocessOutputMode::File { .. } => {
                return Err(SubprocessError::InvalidSpec {
                    detail: "hypershell provider does not support file-directed output yet".into(),
                });
            }
            SubprocessOutputMode::Inherit => {}
            SubprocessOutputMode::Capture { max_bytes } => budget += *max_bytes,
        }
    }
    Ok((budget > 0).then(|| u64::try_from(budget).unwrap_or(PROTOCOL_STDIN_LIMIT as u64)))
}

enum JobState {
    /// job.run 提交中，job_id 未知。
    Submitting,
    /// job.run 已受理。
    Running {
        job_id: String,
    },
    /// 终态缓存；wait 直接返回。
    Done(Box<SubprocessOutcome>),
    Failed(SubprocessError),
}

/// 一次已提交的 HyperShell 任务。
pub struct JobHandle {
    daemon: Arc<HypershellDaemon>,
    /// 任务结束时沙箱报告的摘要。
    summary: Mutex<Option<JobSummary>>,
    poll_timeout_ms: u64,
    merge_output: bool,
    restrictions: Option<crate::protocol::JobRestrictions>,
    state: Mutex<JobState>,
    advanced: tokio::sync::Notify,
}

impl JobHandle {
    fn set_state(&self, update: impl FnOnce(&mut JobState)) {
        update(&mut self.state.lock().expect("hypershell job state poisoned"));
    }

    async fn submit(
        &self,
        session: crate::daemon::PolicySession,
        argv: Vec<String>,
        cwd: String,
        env: Option<BTreeMap<String, String>>,
        stdin: Option<String>,
        max_output_bytes: Option<u64>,
        restrictions: Option<crate::protocol::JobRestrictions>,
    ) -> Result<String, SubprocessError> {
        let response = self
            .daemon
            .call(|id| Request::JobRun {
                id,
                instance_id: session.instance_id,
                generation: session.generation,
                argv,
                cwd: Some(cwd),
                env,
                stdin,
                timeout_ms: None,
                max_output_bytes,
                restrictions,
            })
            .await
            .map_err(|error| SubprocessError::Spawn {
                detail: error.to_string(),
            })?;
        match response {
            crate::protocol::Response::JobStarted { job_id, .. } => Ok(job_id),
            crate::protocol::Response::Error { code, message, .. } => Err(SubprocessError::Spawn {
                detail: format!("hypershell rejected the job: {code}: {message}"),
            }),
            _ => Err(SubprocessError::Spawn {
                detail: "unexpected job.run response".into(),
            }),
        }
    }

    async fn wait_until_running(&self) -> Result<String, SubprocessError> {
        loop {
            // 先注册 waiter 再复查状态，避免提交完成发生在两步之间时丢失唤醒。
            // 只由状态推进方调用 notify_waiters；等待方不得自行唤醒。
            let notified = self.advanced.notified();
            {
                let state = self.state.lock().expect("hypershell job state poisoned");
                match &*state {
                    JobState::Running { job_id } => return Ok(job_id.clone()),
                    // 并发完成：调用方各自再判终态，这里只报告不可等待。
                    JobState::Done(_) => return Err(SubprocessError::Unavailable),
                    JobState::Failed(error) => return Err(error.clone()),
                    JobState::Submitting => {}
                }
            }
            notified.await;
        }
    }

    async fn outcome(&self) -> Result<SubprocessOutcome, SubprocessError> {
        let job_id = match self.wait_until_running().await {
            Ok(job_id) => job_id,
            Err(error) => return Err(error),
        };
        loop {
            let response = self
                .daemon
                .call(|id| Request::JobWait {
                    id,
                    job_id: job_id.clone(),
                    timeout_ms: self.poll_timeout_ms,
                })
                .await
                .map_err(|error| SubprocessError::Wait {
                    detail: error.to_string(),
                })?;
            match response {
                crate::protocol::Response::JobPending { .. } => continue,
                crate::protocol::Response::JobDone { result, .. } => {
                    *self.summary.lock().expect("hypershell job summary poisoned") =
                        Some(JobSummary::from(&result));
                    let outcome = self.to_outcome(result);
                    self.set_state(|state| {
                        *state = JobState::Done(Box::new(outcome.clone()));
                    });
                    return Ok(outcome);
                }
                crate::protocol::Response::Error { code, message, .. } => {
                    let error = SubprocessError::Wait {
                        detail: format!("hypershell job.wait failed: {code}: {message}"),
                    };
                    self.set_state(|state| {
                        *state = JobState::Failed(error.clone());
                    });
                    return Err(error);
                }
                _ => {
                    return Err(SubprocessError::Wait {
                        detail: "unexpected job.wait response".into(),
                    });
                }
            }
        }
    }

    /// job.done 结果 → SubprocessOutcome。TODO(P1 缺口 1/2)。
    fn to_outcome(&self, result: crate::protocol::JobResult) -> SubprocessOutcome {
        let stdout = decode_b64(result.stdout.as_deref());
        let stderr = decode_b64(result.stderr.as_deref());
        let (stdout, stderr) = if self.merge_output {
            // TODO(P1 缺口 2): 丢失 provider-observed ordering。
            let mut merged = stdout;
            merged.extend_from_slice(&stderr);
            (merged, Vec::new())
        } else {
            (stdout, stderr)
        };
        SubprocessOutcome {
            exit_code: result.exit_code,
            signal: None,
            stdout: captured(stdout),
            stderr: captured(stderr),
        }
    }
}

impl JobHandle {
    /// 任务结束后沙箱报告的摘要；任务未结束时为 None。
    pub fn summary(&self) -> Option<JobSummary> {
        self.summary
            .lock()
            .expect("hypershell job summary poisoned")
            .clone()
    }
}

/// 任务结束时 HyperShell 报告的摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobSummary {
    /// 结束原因的名称，例如 exited、timeout、output_limit。
    pub reason: Option<String>,
    /// 整个进程树是否已回收。
    pub reaped: Option<bool>,
}

impl From<&crate::protocol::JobResult> for JobSummary {
    fn from(result: &crate::protocol::JobResult) -> Self {
        Self {
            reason: result
                .reason
                .as_ref()
                .and_then(|reason| reason.get("kind"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            reaped: result.reaped,
        }
    }
}

impl SubprocessHandle for JobHandle {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome> {
        Box::pin(async move {
            if let JobState::Done(outcome) =
                &*self.state.lock().expect("hypershell job state poisoned")
            {
                return Ok((**outcome).clone());
            }
            self.outcome().await
        })
    }

    fn terminate(&self) -> SubprocessFuture<'_, ()> {
        Box::pin(async move {
            let job_id = match self.wait_until_running().await {
                Ok(job_id) => job_id,
                // 提交失败即无进程可终止：幂等成功。
                Err(_) => return Ok(()),
            };
            if matches!(
                &*self.state.lock().expect("hypershell job state poisoned"),
                JobState::Done(_)
            ) {
                return Ok(());
            }
            let response = self
                .daemon
                .call(|id| Request::JobKill { id, job_id })
                .await
                .map_err(|error| SubprocessError::Terminate {
                    detail: error.to_string(),
                })?;
            match response {
                // job 已结束：kill 幂等语义下同样视为成功。
                crate::protocol::Response::JobKilled { .. }
                | crate::protocol::Response::Error { .. } => Ok(()),
                _ => Err(SubprocessError::Terminate {
                    detail: "unexpected job.kill response".into(),
                }),
            }
        })
    }
}

fn decode_b64(encoded: Option<&str>) -> Vec<u8> {
    use base64::Engine;
    encoded
        .and_then(|encoded| {
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()
        })
        .unwrap_or_default()
}

fn captured(bytes: Vec<u8>) -> CapturedStream {
    // TODO(P1 缺口 1): hypershell 截断语义对齐后填充 truncated/total_bytes。
    CapturedStream {
        truncated: false,
        total_bytes: bytes.len() as u64,
        bytes,
    }
}
