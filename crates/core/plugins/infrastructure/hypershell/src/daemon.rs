//! 宿主侧 `hypershell serve --stdio` 守护进程监督。
//!
//! 插件拥有该子进程的完整生命周期：启动、握手、策略注册、
//! 帧收发与关停回收。stdin EOF 触发服务自回收；关停必须等待
//! 子进程退出确认，超时才升级为 kill——与 SubprocessHandle 的
//! “回执确认释放”语义对齐。shutdown 幂等，供代次退休重复调用。

use crate::protocol::{self, Request, Response};
use std::{
    io,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// 一次已注册的策略会话。
#[derive(Clone, Debug)]
pub struct PolicySession {
    pub instance_id: String,
    pub generation: u64,
}

pub struct HypershellDaemon {
    child: Mutex<Option<Child>>,
    /// 单连接串行收发。协议保证按请求顺序响应；生产化时可改为
    /// 流水线（writer/reader 任务 + 按 id 匹配的 pending 表）。
    /// None 表示已关停。
    io: tokio::sync::Mutex<Option<(ChildStdin, ChildStdout)>>,
    next_id: AtomicU64,
    session: PolicySession,
}

impl HypershellDaemon {
    /// 启动守护进程并完成 hello / policy.register 握手。
    pub async fn start(
        binary: &Path,
        profile: Option<&str>,
        policy_source: Option<&str>,
        workspace: &Path,
    ) -> io::Result<Self> {
        let mut command = Command::new(binary);
        command
            .arg("serve")
            .arg("--stdio")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            io::Error::other(format!(
                "failed to start hypershell daemon at {}: {error}",
                binary.display()
            ))
        })?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut daemon = Self {
            child: Mutex::new(Some(child)),
            io: tokio::sync::Mutex::new(Some((stdin, stdout))),
            next_id: AtomicU64::new(1),
            session: PolicySession {
                instance_id: String::new(),
                generation: 0,
            },
        };

        let hello = daemon
            .call(|id| Request::Hello {
                id,
                proto: protocol::PROTO_VERSION,
            })
            .await?;
        match hello {
            Response::HelloOk {
                proto, features, ..
            } if proto == protocol::PROTO_VERSION => {
                // TODO(P1 决策): 校验 features 是否包含本 provider 依赖的能力
                // （如 Linux per-stream stdout_max/stderr_max），缺失即 fail-closed。
                let _ = features;
            }
            Response::Error { code, message, .. } => {
                return Err(handshake_failure("hello", code, message));
            }
            _ => return Err(io::Error::other("unexpected hypershell hello response")),
        }

        let workspace = workspace
            .to_str()
            .ok_or_else(|| io::Error::other("workspace path is not UTF-8"))?
            .to_owned();
        let register = daemon
            .call(|id| Request::PolicyRegister {
                id,
                profile: profile.map(str::to_owned),
                source: policy_source.map(str::to_owned),
                workspace,
            })
            .await?;
        match register {
            Response::PolicyOk {
                instance_id,
                generation,
                ..
            } => {
                daemon.session = PolicySession {
                    instance_id,
                    generation,
                };
            }
            Response::Error { code, message, .. } => {
                return Err(handshake_failure("policy.register", code, message));
            }
            _ => return Err(io::Error::other("unexpected policy.register response")),
        }
        Ok(daemon)
    }

    /// 启动时注册的策略会话。
    pub fn session(&self) -> &PolicySession {
        &self.session
    }

    /// 为另一个工作目录再注册一份策略。每个会话的工作目录不同，命令的
    /// 工作目录必须落在已注册策略的工作区里，所以按工作目录分别注册。
    pub async fn register_policy(&self, workspace: &Path) -> io::Result<PolicySession> {
        let workspace = workspace
            .to_str()
            .ok_or_else(|| io::Error::other("workspace path is not UTF-8"))?
            .to_owned();
        let register = self
            .call(|id| Request::PolicyRegister {
                id,
                profile: None,
                source: None,
                workspace,
            })
            .await?;
        match register {
            Response::PolicyOk {
                instance_id,
                generation,
                ..
            } => Ok(PolicySession {
                instance_id,
                generation,
            }),
            Response::Error { code, message, .. } => Err(handshake_failure(
                "policy.register",
                code,
                message,
            )),
            _ => Err(io::Error::other("unexpected policy.register response")),
        }
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::AcqRel)
    }

    /// 发送一帧并等待同 id 响应。id 由本方法分配，调用方经闭包构造请求。
    pub async fn call(&self, build: impl FnOnce(u64) -> Request) -> io::Result<Response> {
        let expected = self.next_id();
        let request = build(expected);
        let frame = protocol::encode_frame(&request)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let mut io = self.io.lock().await;
        let Some((stdin, stdout)) = io.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "hypershell daemon is shutting down",
            ));
        };
        use tokio::io::AsyncWriteExt;
        stdin.write_all(&frame).await?;
        stdin.flush().await?;
        let response = protocol::decode_frame(stdout).await?;
        match response_id(&response) {
            Some(id) if id == expected => Ok(response),
            Some(id) => Err(io::Error::other(format!(
                "hypershell response id {id} does not match request id {expected}"
            ))),
            None => Err(io::Error::other("hypershell response carries no id")),
        }
    }

    /// 关停：先释放策略注册，再以 stdin EOF 触发自回收，等待退出确认，
    /// 超时升级为 kill。幂等；返回值即回收回执，供插件代次退休使用。
    pub async fn shutdown(&self, grace: Duration) -> io::Result<()> {
        let session = self.session.clone();
        // forget 失败不阻断关停：EOF 本身即触发服务自回收。
        let _ = self
            .call(|id| Request::PolicyForget {
                id,
                instance_id: session.instance_id,
                generation: session.generation,
            })
            .await;
        // 关闭 stdio 管道触发服务自回收。
        self.io.lock().await.take();
        let Some(mut child) = self.child.lock().ok().and_then(|mut slot| slot.take()) else {
            return Ok(());
        };
        match tokio::time::timeout(grace, child.wait()).await {
            Ok(status) => {
                let _ = status?;
                Ok(())
            }
            Err(_) => {
                child.kill().await?;
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "hypershell daemon did not exit within shutdown grace",
                ))
            }
        }
    }
}

fn response_id(response: &Response) -> Option<u64> {
    match response {
        Response::HelloOk { id, .. }
        | Response::ProbeOk { id, .. }
        | Response::PolicyOk { id, .. }
        | Response::JobStarted { id, .. }
        | Response::JobPending { id, .. }
        | Response::JobDone { id, .. }
        | Response::JobKilled { id, .. }
        | Response::Error { id, .. } => Some(*id),
        Response::Other => None,
    }
}

fn handshake_failure(stage: &str, code: String, message: String) -> io::Error {
    io::Error::other(format!("hypershell {stage} failed: {code}: {message}"))
}
