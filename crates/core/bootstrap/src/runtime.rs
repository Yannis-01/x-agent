//! Core process Tokio runtime support; Cordis remains the sole plugin kernel.

/// Thread budget for the product runtime. Async workers multiplex I/O and do
/// not need one thread per core; the blocking pool is capped so bursty
/// `spawn_blocking` work cannot reserve unbounded thread stacks. Load tests
/// can override both through the environment.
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
            worker_threads: resolve(
                std::env::var("CODEAGENT_TOKIO_WORKER_THREADS").ok().as_deref(),
                default_workers(parallelism),
                1,
                64,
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

fn default_workers(parallelism: usize) -> usize {
    parallelism.clamp(1, 8)
}

fn resolve(raw: Option<&str>, default: usize, min: usize, max: usize) -> usize {
    raw.and_then(|value| value.parse::<usize>().ok())
        .map(|value| value.clamp(min, max))
        .unwrap_or(default)
}

pub(crate) fn run<T>(
    work: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    let threads = RuntimeThreads::from_env();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads.worker_threads)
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
