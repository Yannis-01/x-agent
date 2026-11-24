//! 只观测真实 Worker。采样句柄的身份由隔离启动和已认证的本机对端绑定。

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

#[cfg(target_os = "linux")]
#[path = "worker_resources/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "worker_resources/macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "worker_resources/windows.rs"]
mod platform;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) use platform::NativeProcess;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
struct NativeProcess;

/// 累计 CPU 时间、当次驻留内存，以及宿主暂存工件的逻辑文件长度。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WorkerProcessResources {
    pub cpu_millis: Option<u64>,
    pub resident_memory_bytes: Option<u64>,
    pub disk_used_bytes: Option<u64>,
}

/// 可独立读取同一 Worker 的资源观测。缺少可信证据时返回 None。
#[derive(Clone, Default)]
pub struct WorkerProcessObservation {
    process: Arc<OnceLock<ObservedProcess>>,
}

struct ObservedProcess {
    native: Option<Arc<NativeProcess>>,
    artifact_bytes: Option<u64>,
    active: AtomicBool,
}

impl WorkerProcessObservation {
    pub fn sample(&self) -> WorkerProcessResources {
        let Some(process) = self.process.get() else {
            return WorkerProcessResources::default();
        };
        let mut resources = process
            .native
            .as_deref()
            .map_or_else(WorkerProcessResources::default, NativeProcess::sample);
        if process.active.load(Ordering::Acquire) {
            resources.disk_used_bytes = process.artifact_bytes;
        } else {
            resources.resident_memory_bytes = None;
        }
        resources
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    pub(crate) fn bind(
        &self,
        native: Option<Arc<NativeProcess>>,
        artifact_bytes: Option<u64>,
    ) -> ProcessObservationLifetime {
        let bound = self
            .process
            .set(ObservedProcess {
                native,
                artifact_bytes,
                active: AtomicBool::new(true),
            })
            .is_ok();
        debug_assert!(bound, "worker process observation may be bound only once");
        ProcessObservationLifetime(self.clone())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl NativeProcess {
    fn sample(&self) -> WorkerProcessResources {
        WorkerProcessResources::default()
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) struct ProcessObservationLifetime(WorkerProcessObservation);

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl Drop for ProcessObservationLifetime {
    fn drop(&mut self) {
        if let Some(process) = self.0.process.get() {
            process.active.store(false, Ordering::Release);
        }
    }
}
