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

/// Limit glibc per-thread malloc arenas in long-lived host and launcher
/// processes unless the operator explicitly overrides `MALLOC_ARENA_MAX`.
fn configure_process_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        static CONFIGURED: std::sync::Once = std::sync::Once::new();
        CONFIGURED.call_once(|| {
            if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
                // SAFETY: `M_ARENA_MAX` safely caps per-thread glibc malloc arenas.
                unsafe {
                    libc::mallopt(libc::M_ARENA_MAX, 2);
                }
            }
        });
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn is_debugger_attached() -> bool {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return false;
    };
    status.lines().any(|line| {
        line.strip_prefix("TracerPid:")
            .is_some_and(|value| value.trim() != "0")
    })
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" fn trim_main_readonly_phdrs(
    info: *mut libc::dl_phdr_info,
    _size: libc::size_t,
    data: *mut libc::c_void,
) -> libc::c_int {
    if info.is_null() || data.is_null() {
        return 0;
    }
    // SAFETY: `dl_iterate_phdr` passes a valid `dl_phdr_info` and our `&usize` page size pointer.
    let info = unsafe { &*info };
    // SAFETY: `data` points to `page_size_usize` on the caller stack for the call duration.
    let page_size = unsafe { *(data as *const usize) };
    // Empty `dlpi_name` identifies the main executable image only; skip shared libraries/vDSO.
    if info.dlpi_name.is_null() || unsafe { *info.dlpi_name } != 0 {
        return 0;
    }
    if !info.dlpi_phdr.is_null() && info.dlpi_phnum > 0 {
        // SAFETY: `dl_iterate_phdr` guarantees `dlpi_phdr` has `dlpi_phnum` entries.
        let phdrs = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
        let mask = page_size - 1;
        for phdr in phdrs {
            if phdr.p_type != libc::PT_LOAD || (phdr.p_flags & libc::PF_W) != 0 {
                continue;
            }
            let seg_start = (info.dlpi_addr as usize).saturating_add(phdr.p_vaddr as usize);
            let seg_len = phdr.p_filesz.min(phdr.p_memsz) as usize;
            let seg_end = seg_start.saturating_add(seg_len);
            let aligned_start = seg_start.saturating_add(mask) & !mask;
            let aligned_end = seg_end & !mask;
            if aligned_end > aligned_start {
                // SAFETY: `aligned_start..aligned_end` lies strictly within an immutable,
                // file-backed `PT_LOAD` (`!PF_W`) mapping of the main executable.
                unsafe {
                    libc::madvise(
                        aligned_start as *mut libc::c_void,
                        aligned_end - aligned_start,
                        libc::MADV_DONTNEED,
                    );
                }
            }
        }
    }
    1
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn release_readonly_executable_pages() {
    if is_debugger_attached() {
        return;
    }
    // SAFETY: `_SC_PAGESIZE` is always safe to query via `sysconf`.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page_size <= 0 || !(page_size as usize).is_power_of_two() {
        return;
    }
    let mut page_size_usize = page_size as usize;
    // SAFETY: `trim_main_readonly_phdrs` reads `page_size_usize` strictly within this synchronous call.
    unsafe {
        libc::dl_iterate_phdr(
            Some(trim_main_readonly_phdrs),
            (&raw mut page_size_usize).cast::<libc::c_void>(),
        );
    }
}

/// Shared hosts and terminal launchers outlive the temporary allocations made
/// while mounting plugins. Return unused pages once, outside the request path.
pub fn release_startup_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: glibc accepts any padding size and only releases unused heap pages.
        unsafe {
            libc::malloc_trim(0);
        }
        release_readonly_executable_pages();
    }
}

pub fn run<T>(
    work: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    configure_process_allocator();
    let threads = RuntimeThreads::from_env();
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    // Windows debug workers also poll the nested CLI/server startup future.
    // Match the executable's debug stack budget without changing release builds.
    #[cfg(all(windows, debug_assertions))]
    builder.thread_stack_size(8 * 1024 * 1024);
    let runtime = builder
        .worker_threads(threads.worker_threads)
        .max_blocking_threads(threads.max_blocking_threads)
        .thread_keep_alive(std::time::Duration::from_secs(2))
        .enable_all()
        .build()?;
    let result = runtime.block_on(work);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}

/// The shared terminal launcher only discovers a resident and waits for its child.
/// Poll its I/O on the calling thread instead of retaining a server worker pool.
pub fn run_launcher<T>(
    work: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    configure_process_allocator();
    let threads = RuntimeThreads::from_env();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(threads.max_blocking_threads.min(2))
        .thread_keep_alive(std::time::Duration::from_millis(200))
        .enable_all()
        .build()?;
    let result = runtime.block_on(work);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}

#[cfg(test)]
#[path = "../tests/unit/runtime/tests.rs"]
mod tests;
