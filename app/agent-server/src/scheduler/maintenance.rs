//! 暂停派发和排空在途 Turn。维护退出后继续使用同一调度器与持久队列。

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant, sleep_until},
};

type Reply = oneshot::Sender<io::Result<()>>;

pub(super) enum Command {
    Drain(Reply),
    Resume(Reply),
}

#[derive(Clone)]
pub(crate) struct MaintenanceDispatch {
    send: mpsc::Sender<Command>,
    receive: Arc<Mutex<Option<mpsc::Receiver<Command>>>>,
}

impl MaintenanceDispatch {
    pub(crate) fn new() -> Self {
        let (send, receive) = mpsc::channel(2);
        Self {
            send,
            receive: Arc::new(Mutex::new(Some(receive))),
        }
    }

    /// 调用者可先封闭 HTTP 接纳并登记排空，随后在异步路径等待调度确认。
    pub(crate) fn begin_drain(&self) -> io::Result<oneshot::Receiver<io::Result<()>>> {
        self.submit(Command::Drain)
    }

    pub(crate) async fn resume(&self) -> io::Result<()> {
        self.submit(Command::Resume)?.await.map_err(|_| stopped())?
    }

    fn submit(
        &self,
        command: impl FnOnce(Reply) -> Command,
    ) -> io::Result<oneshot::Receiver<io::Result<()>>> {
        let (reply, answer) = oneshot::channel();
        self.send
            .try_send(command(reply))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Closed(_) => stopped(),
                mpsc::error::TrySendError::Full(_) => busy(),
            })?;
        Ok(answer)
    }

    fn claim(&self) -> io::Result<mpsc::Receiver<Command>> {
        self.receive
            .lock()
            .map_err(|_| stopped())?
            .take()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "maintenance scheduler already attached",
                )
            })
    }
}

struct Drain {
    deadline: Option<Instant>,
    reply: Reply,
    failure: Option<io::Error>,
}

enum Phase {
    Serving,
    Draining(Drain),
    Paused { drained: bool },
}

pub(super) struct Maintenance {
    commands: Option<mpsc::Receiver<Command>>,
    phase: Phase,
    fence: Option<watch::Sender<bool>>,
}

impl Maintenance {
    pub(super) fn attach(control: Option<&MaintenanceDispatch>) -> io::Result<Self> {
        Ok(Self {
            commands: control.map(MaintenanceDispatch::claim).transpose()?,
            phase: Phase::Serving,
            fence: control.map(|_| watch::channel(false).0),
        })
    }

    pub(super) fn serving(&self) -> bool {
        matches!(self.phase, Phase::Serving)
    }

    pub(super) fn signal(&self, shutdown: &watch::Receiver<bool>) -> watch::Receiver<bool> {
        self.fence
            .as_ref()
            .map_or_else(|| shutdown.clone(), watch::Sender::subscribe)
    }

    pub(super) fn close_fence(&self) {
        if let Some(fence) = &self.fence {
            fence.send_replace(true);
        }
    }

    pub(super) async fn command(&mut self) -> Command {
        if let Some(commands) = &mut self.commands {
            if let Some(command) = commands.recv().await {
                return command;
            }
            self.commands = None;
        }
        std::future::pending().await
    }

    pub(super) fn apply(&mut self, command: Command, timeout: Duration) {
        match (command, &self.phase) {
            (Command::Drain(reply), Phase::Serving) => {
                // 已进入内核的作业继续运行。尚未取得租约的作业必须退出。
                self.close_fence();
                self.phase = Phase::Draining(Drain {
                    deadline: Some(Instant::now() + timeout),
                    reply,
                    failure: None,
                });
            }
            (Command::Drain(reply), Phase::Paused { drained }) => {
                let result = if *drained {
                    Ok(())
                } else {
                    Err(io::Error::other("turn drain failed"))
                };
                let _ = reply.send(result);
            }
            (Command::Resume(reply), Phase::Paused { .. }) => {
                // 只为后续作业创建新栅栏，旧作业的接纳信号始终保持关闭。
                self.fence = Some(watch::channel(false).0);
                self.phase = Phase::Serving;
                let _ = reply.send(Ok(()));
            }
            (Command::Resume(reply), Phase::Serving) => {
                let _ = reply.send(Ok(()));
            }
            (Command::Drain(reply) | Command::Resume(reply), Phase::Draining(_)) => {
                let _ = reply.send(Err(busy()));
            }
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let Phase::Draining(drain) = &self.phase else {
            return None;
        };
        drain.deadline
    }

    pub(super) fn timed_out(&mut self) {
        if let Phase::Draining(drain) = &mut self.phase {
            drain.deadline = None;
        }
    }

    pub(super) fn record_failure(&mut self, error: io::Error) {
        if let Phase::Draining(drain) = &mut self.phase {
            drain.failure.get_or_insert(error);
        }
    }

    pub(super) fn finish_if_idle(&mut self, idle: bool) {
        if idle && matches!(self.phase, Phase::Draining(_)) {
            let Phase::Draining(drain) =
                std::mem::replace(&mut self.phase, Phase::Paused { drained: false })
            else {
                unreachable!("drain phase was just checked");
            };
            self.phase = Phase::Paused {
                drained: drain.failure.is_none(),
            };
            let _ = drain.reply.send(drain.failure.map_or(Ok(()), Err));
        }
    }
}

pub(super) async fn wait_deadline(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        sleep_until(deadline).await;
    } else {
        std::future::pending().await
    }
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "turn scheduler is stopped")
}

fn busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "turn maintenance is in progress")
}
