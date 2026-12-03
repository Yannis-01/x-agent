//! 协作后台任务由发布它们的 Cordis 代次负责停止和等待。

use super::shutdown::{ShutdownSignal, wait_for_shutdown};
use cordis_plugin_sdk::GenerationCancellation;
use futures_util::{FutureExt, future::join_all};
use std::{
    io,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{oneshot, watch},
    task::{JoinError, JoinHandle},
};

use background_jobs_contracts::services::Completion;

pub(super) struct CooperativeJobs {
    cancellation: GenerationCancellation,
    parent: watch::Receiver<bool>,
    stop: watch::Sender<bool>,
    jobs: Mutex<Jobs>,
}

#[derive(Default)]
struct Jobs {
    closed: bool,
    completions: Vec<Completion>,
}

impl CooperativeJobs {
    pub(super) fn new(cancellation: GenerationCancellation, parent: watch::Receiver<bool>) -> Self {
        Self {
            cancellation,
            parent,
            stop: watch::channel(false).0,
            jobs: Mutex::default(),
        }
    }

    pub(super) fn start(
        &self,
        launch: impl FnOnce(watch::Receiver<bool>) -> JoinHandle<()>,
    ) -> io::Result<Completion> {
        let mut jobs = self
            .jobs
            .lock()
            .map_err(|_| io::Error::other("cooperative jobs state is poisoned"))?;
        if jobs.closed || self.cancellation.is_cancelled() {
            return Err(io::Error::other("cooperative jobs generation closed"));
        }
        // Register the pending launch before calling arbitrary consumer code.
        // Dropping the sender on panic also releases this pending slot.
        let (launched, pending) = oneshot::channel::<JoinHandle<Result<(), JoinError>>>();
        let completion = async move {
            match pending.await {
                Ok(task) => task.await.and_then(|result| result).map_err(Arc::new),
                Err(_) => Ok(()),
            }
        }
        .boxed()
        .shared();
        jobs.completions.push(completion.clone());
        drop(jobs);
        let parent = self.parent.clone();
        let stop = self.stop.clone();
        if *parent.borrow() || parent.has_changed().is_err() {
            stop.send_replace(true);
        }
        // 启动器只构建任务并交付句柄。它必须使用本代次的停止信号。
        let mut job = launch(stop.subscribe());
        let task = tokio::spawn(async move {
            tokio::select! {
                biased;
                () = wait_for_shutdown(Some(ShutdownSignal(parent))) => {
                    stop.send_replace(true);
                    job.await
                }
                result = &mut job => result,
            }
        });
        let _ = launched.send(task);
        Ok(completion)
    }

    pub(super) async fn close(&self) -> Result<(), Arc<JoinError>> {
        self.stop.send_replace(true);
        let jobs = {
            let mut jobs = self.jobs.lock().unwrap_or_else(|error| error.into_inner());
            {
                jobs.closed = true;
                std::mem::take(&mut jobs.completions)
            }
        };
        // 已领取的阻塞写须汇合。显式停止与卸载观察同一个完成结果。
        join_all(jobs).await.into_iter().collect()
    }
}
