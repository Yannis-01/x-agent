//! 一个 Engine 共享一个 epoch 时钟；没有活动调用时暂停计时。

use std::{
    io,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use wasmtime::Engine;

const TICK_INTERVAL: Duration = Duration::from_millis(5);

pub(crate) struct EpochClock {
    stopped: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl EpochClock {
    pub(super) fn start(engine: Engine, active: Arc<AtomicUsize>) -> io::Result<Self> {
        let stopped = Arc::new(AtomicBool::new(false));
        let closing = Arc::clone(&stopped);
        let worker = thread::Builder::new()
            .name("codeagent-wasm-clock".into())
            .spawn(move || {
                while !closing.load(Ordering::Acquire) {
                    if active.load(Ordering::Acquire) == 0 {
                        thread::park();
                    } else {
                        thread::park_timeout(TICK_INTERVAL);
                        if !closing.load(Ordering::Acquire) {
                            engine.increment_epoch();
                        }
                    }
                }
            })?;
        Ok(Self {
            stopped,
            worker: Mutex::new(Some(worker)),
        })
    }

    pub(super) fn wake(&self) {
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            worker.thread().unpark();
        }
    }
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

impl Drop for EpochClock {
    fn drop(&mut self) {
        self.stop();
    }
}
