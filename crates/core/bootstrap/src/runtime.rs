//! Core process Tokio runtime support; Cordis remains the sole plugin kernel.

/// Thread budget for the product runtime. Async workers multiplex I/O and do
/// not need one thread per core; the blocking pool is capped so bursty
/// `spawn_blocking` work cannot reserve unbounded thread stacks. Load tests
/// can override both through the environment. Worker count keeps Tokio's
/// native TOKIO_WORKER_THREADS semantics when the product variable is unset,
/// so existing deployments do not silently change on upgrade.
pub(crate) struct RuntimeThreads {
    pub worker_threads: usize,
    pub max_blocking_threads: usize,
}

impl RuntimeThreads {
    pub fn from_env() -> Self {
        let parallelism = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(4);
        Self {
            worker_threads: workers_from(
                std::env::var("CODEAGENT_TOKIO_WORKER_THREADS")
                    .ok()
                    .as_deref(),
                std::env::var("TOKIO_WORKER_THREADS").ok().as_deref(),
                parallelism,
            ),
            max_blocking_threads: resolve(
                std::env::var("CODEAGENT_TOKIO_MAX_BLOCKING_THREADS")
                    .ok()
                    .as_deref(),
                128,
                1,
                512,
            ),
        }
    }
}

/// 产品变量优先（钳制 1..=64）；未设置时沿用 Tokio 原生 TOKIO_WORKER_THREADS
/// 的有效正整数值（不设产品上限，保持升级前语义）；两者皆无/无效时取
/// min(核数, 2) 默认。
fn workers_from(product: Option<&str>, legacy: Option<&str>, parallelism: usize) -> usize {
    if let Some(value) = product.and_then(|v| v.parse::<usize>().ok()) {
        return value.clamp(1, 64);
    }
    if let Some(value) = legacy
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
    {
        return value;
    }
    default_workers(parallelism)
}

fn default_workers(parallelism: usize) -> usize {
    parallelism.clamp(1, 2)
}

fn resolve(raw: Option<&str>, default: usize, min: usize, max: usize) -> usize {
    raw.and_then(|value| value.parse::<usize>().ok())
        .map(|value| value.clamp(min, max))
        .unwrap_or(default)
}

/// Shared hosts and terminal launchers outlive the temporary allocations made
/// while mounting plugins. Return unused pages once, outside the request path.
pub(crate) fn release_startup_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: glibc accepts any padding size and only releases unused heap pages.
    unsafe {
        libc::malloc_trim(0);
    }
}

pub(crate) fn run<T>(
    work: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    let threads = RuntimeThreads::from_env();
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    // Windows debug workers also poll the nested CLI/server startup future.
    // Match the executable's debug stack budget without changing release builds.
    #[cfg(all(windows, debug_assertions))]
    builder.thread_stack_size(8 * 1024 * 1024);
    let runtime = builder
        .worker_threads(threads.worker_threads)
        .max_blocking_threads(threads.max_blocking_threads)
        .enable_all()
        .build()?;
    let result = runtime.block_on(work);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}

/// The shared terminal launcher only discovers a resident and waits for its child.
/// Poll its I/O on the calling thread instead of retaining a server worker pool.
pub(crate) fn run_launcher<T>(
    work: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    let threads = RuntimeThreads::from_env();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(threads.max_blocking_threads)
        .enable_all()
        .build()?;
    let result = runtime.block_on(work);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}

#[cfg(test)]
#[path = "../tests/unit/runtime/tests.rs"]
mod tests;
