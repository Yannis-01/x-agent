//! 内部任务派发接缝：LoopDriver 在接纳后由内核自行推进。
//!
//! 这不是宿主必需端口。默认 [`ThreadSpawner`] 用独立线程＋最小 park/unpark
//! 执行器驱动 Future，不绑定任何异步运行时；Cordis 代次内由插件适配层改用
//! 代次所有的 `spawn_task`，退役时随代次取消。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use agent_core_spec::agent_kernel::{KernelError, KernelErrorCode};
use futures_util::future::BoxFuture;

/// 派发一个 `'static` 驱动 Future；失败返回结构化错误，不静默丢弃。
pub trait LoopSpawner: Send + Sync {
    /// 接管 Future 的所有权并在后台推进到完成。
    fn spawn(&self, future: BoxFuture<'static, ()>) -> Result<(), KernelError>;
}

/// 默认派发器：每个 Run 一个独立线程，park/unpark 最小执行器。
#[derive(Default)]
pub struct ThreadSpawner;

impl LoopSpawner for ThreadSpawner {
    fn spawn(&self, future: BoxFuture<'static, ()>) -> Result<(), KernelError> {
        std::thread::Builder::new()
            .name("agent-kernel-loop".to_string())
            .spawn(move || block_on(future))
            .map(|_| ())
            .map_err(|_| {
                KernelError::new(
                    KernelErrorCode::ResourceExhausted,
                    "unable to spawn the loop driver thread",
                )
            })
    }
}

/// 唤醒器：把 Waker 绑定到当前线程的 unpark。
struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// 最小阻塞执行器：poll 到 Pending 时 park，唤醒后继续。
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = Pin::from(Box::new(future));
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::park(),
        }
    }
}
